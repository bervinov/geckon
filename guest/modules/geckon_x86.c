// SPDX-License-Identifier: GPL-2.0-only
/*
 * What the translator of programs for Intel (FEX, see guest/x86) needs from the kernel.
 *
 * 1. The memory order of Intel. Its programs expect every processor to see writes in the order they
 *    were made. Apple processors have a mode for that, and with it the translator need not spell the
 *    order out. The mode would only slow ordinary programs down, so it is on while a processor runs
 *    a translated process, and off while it runs any other program.
 *
 * 2. Ready code. The translator runs inside containers and does not see the disk of the virtual
 *    machine. It shows where a program is mapped and gets what was translated from these very
 *    contents. A container can't bring code of its own: it only tells which places of a program it
 *    had to translate, and a service of the virtual machine (geckon-x86.c) translates them again itself.
 *    Files of ready code are named after contents of programs. To find out what is in a program,
 *    the service has to read all of it, so here we remember that, until the program changes.
 *
 * QEMU, the other translator, needs one more thing, and for it alone the module does only this:
 *
 * 3. Addresses of Intel. A program there has 47 bits for them, and some keep something else in the rest
 *    of a pointer: the garbage collector of Go, jemalloc (Redis). QEMU since version 9 gives a program
 *    memory wherever Linux finds it, on arm64 that is right below 2^48, and such programs crash
 *    (https://gitlab.com/qemu-project/qemu/-/work_items/2560). FEX keeps to 47 bits itself.
 */
#include <linux/auxvec.h>
#include <linux/binfmts.h>
#include <linux/cpuhotplug.h>
#include <linux/file.h>
#include <linux/folio_batch.h>
#include <linux/fs.h>
#include <linux/hashtable.h>
#include <linux/iversion.h>
#include <linux/jhash.h>
#include <linux/mm.h>
#include <linux/module.h>
#include <linux/mount.h>
#include <linux/namei.h>
#include <linux/pagemap.h>
#include <linux/percpu.h>
#include <linux/pid_namespace.h>
#include <linux/poll.h>
#include <linux/proc_fs.h>
#include <linux/sched.h>
#include <linux/sched/signal.h>
#include <linux/syscore_ops.h>
#include <linux/tracepoint.h>
#include <linux/uaccess.h>
#include <trace/events/sched.h>
#include <asm/barrier.h>
#include <asm/sysreg.h>
#include "geckon_x86.h"

#define ACTLR_ENTSO BIT(1)

static bool order;
module_param(order, bool, 0444);
MODULE_PARM_DESC(order, "The processor can keep the order. Trying is not safe: the host may stop the machine");

static char *ready_path;
module_param_named(ready, ready_path, charp, 0444);
MODULE_PARM_DESC(ready, "Folder of ready code");

static char *spare_path;
module_param_named(spare, spare_path, charp, 0444);
MODULE_PARM_DESC(spare, "Another translator, QEMU. Gets addresses below 2^47, and with ready= programs that the first one can't run");

#define PLACES_MOST (1 << 12)	/* in one lesson. The translator never has more, and learn() has a loop in a loop */
#define WAITING_MOST (1 << 20)	/* in all of them */
#define LESSON_LEAST (1 << 9)	/* a short lesson takes memory too */
#define KNOWN_MOST (1 << 14)

struct lesson {
	struct list_head list;
	const struct pid_namespace *from; /* only to tell containers apart, it may be gone already */
	u32 count;
	struct file *program;
	struct x86_contents contents;
	u32 places[] __counted_by(count);
};

/* A file whose contents the service has read or was asked to read. No name: there is no ready code for them yet. */
struct known {
	struct hlist_node node;
	struct x86_contents contents;
	char ready[sizeof_field(struct x86_lesson, ready)];
};

static struct file *ready, *spare;
static struct vfsmount *home; /* the disk of ready code once more: here Linux can note the time of reading */
static struct tracepoint *tp_switch, *tp_exec;
static struct proc_dir_entry *entry;
static bool lowering;
static unsigned int at_flags;
static u64 plain;
static DEFINE_PER_CPU(bool, ordered);

static LIST_HEAD(lessons);
static unsigned int waiting;
static DEFINE_HASHTABLE(known, 10);
static unsigned int known_count;
static DEFINE_SPINLOCK(lock);
static DECLARE_WAIT_QUEUE_HEAD(arrived);

/* binfmt_misc marks processes whose translator works in the name of the program (flag T). */
static __always_inline bool translated(const struct mm_struct *mm)
{
	return mm->saved_auxv[at_flags] & AT_FLAGS_TRANSPARENT_INTERP;
}

/* Preemption is off. */
static __always_inline void follow(const struct mm_struct *mm)
{
	bool want = translated(mm);

	if (likely(want == __this_cpu_read(ordered)))
		return;
	__this_cpu_write(ordered, want);
	write_sysreg(want ? plain | ACTLR_ENTSO : plain, actlr_el1);
	isb();
}

static void on_switch(void *data, bool preempt, struct task_struct *prev, struct task_struct *next,
		      unsigned int prev_state)
{
	/* Kernel threads do not care, and soon the same program will be back. */
	if (next->mm)
		follow(next->mm);
}

static void on_exec(void *data, struct task_struct *p, pid_t old_pid, struct linux_binprm *bprm)
{
	guard(irqsave)();
	follow(p->mm);
}

/*
 * A process has just become QEMU, and there is nothing of its program in memory yet. Linux looks for room from mmap_base
 * down, so it is enough to move the base by a half of all addresses: the random part of it stays as it was, and so do the
 * stack, vdso and the rest of QEMU itself, above. A child inherits the base, the next exec chooses a new one. When Linux
 * looks from below instead (ulimit -s unlimited), it starts at 2^46, and there is nothing to do.
 */
static void on_spare(void *data, struct task_struct *p, pid_t old_pid, struct linux_binprm *bprm)
{
	if (file_inode(bprm->file) == file_inode(spare) && p->mm->mmap_base > BIT(47))
		p->mm->mmap_base -= BIT(47);
}

/* A processor that was off, and the first one after sleep, starts without the order. */
static void forget_order(void *data)
{
	write_sysreg(plain, actlr_el1);
	isb();
	__this_cpu_write(ordered, false);
}

static int on_cpu(unsigned int cpu)
{
	guard(irqsave)();
	forget_order(NULL);
	return 0;
}

static const struct syscore_ops wake_ops = { .resume = forget_order };
static struct syscore wake = { .ops = &wake_ops };

/*
 * For a container a program is a file of an image on the disk of the virtual machine, the same for all containers of the
 * image. The disk counts changes of each file, dates do not matter. The counter is read first: a change through memory that
 * it could miss needs somebody who still has the file open for writing.
 */
static int read_contents(const struct file *file, struct x86_contents *c)
{
	struct inode *inode = file_inode(file);
	struct timespec64 changed = inode_get_ctime(inode);

	/* A foreign disk could lie about its files. */
	if (!S_ISREG(inode->i_mode) || inode->i_sb != file_inode(ready)->i_sb || !IS_I_VERSION(inode))
		return -EXDEV;
	*c = (struct x86_contents) {
		.inode = inode->i_ino,
		.changes = inode_query_iversion(inode),
		.size = i_size_read(inode),
		.seconds = changed.tv_sec,
		.nanoseconds = changed.tv_nsec,
		.generation = inode->i_generation,
	};
	smp_mb();
	return inode_is_open_for_write(inode) ? -ETXTBSY : 0;
}

/*
 * One change can come after the last writer is gone, and no counter will see it. A program asks for a direct read or for
 * process_vm_writev into a page of the file, drops the mapping and closes the file, and the bytes are still on their way.
 * The page is pinned until they arrive. For a small page a pin is worth 1024 references, and a mapping is worth one.
 */
static bool pinned(struct folio *folio)
{
	if (folio_has_pincount(folio))
		return folio_maybe_dma_pinned(folio);
	return folio_ref_count(folio) - folio_mapcount(folio) >= (int)(GUP_PIN_COUNTING_BIAS / 2);
}

static bool any_pinned(struct address_space *mapping)
{
	struct folio_batch batch;
	pgoff_t next = 0;
	bool found = false;
	int i;

	folio_batch_init(&batch);
	while (!found && filemap_get_folios(mapping, &next, ULONG_MAX, &batch)) {
		for (i = 0; i < folio_batch_count(&batch); i++)
			found |= pinned(batch.folios[i]);
		folio_batch_release(&batch);
		cond_resched();
	}
	return found;
}

static bool same_contents(const struct x86_contents *a, const struct x86_contents *b)
{
	return !memcmp(a, b, sizeof(*a));
}

/* The lock is held. */
static struct known *recall(const struct x86_contents *c)
{
	struct known *k;

	hash_for_each_possible(known, k, node, jhash(c, sizeof(*c), 0))
		if (same_contents(&k->contents, c))
			return k;
	return NULL;
}

static void drop(struct known *k)
{
	hash_del(&k->node);
	known_count--;
	kfree(k);
}

static void drop_all(void)
{
	struct hlist_node *next;
	struct known *k;
	int i;

	hash_for_each_safe(known, i, next, k, node)
		drop(k);
}

/* No matter if it has to forget something: the service will be asked again. An empty name never replaces a real one. */
static int remember(const struct x86_contents *c, const char *name)
{
	struct known *new = kzalloc(sizeof(*new), GFP_KERNEL), *k;

	if (!new)
		return -ENOMEM;
	new->contents = *c;
	strscpy(new->ready, name);
	guard(spinlock)(&lock);
	k = recall(c);
	if (k) {
		if (*name)
			strscpy(k->ready, name);
		kfree(new);
		return 0;
	}
	if (known_count >= KNOWN_MOST)
		drop_all();
	hash_add(known, &new->node, jhash(c, sizeof(*c), 0));
	known_count++;
	return 0;
}

struct place {
	struct file *file;
	u64 start, end, offset;
};

static int find_place(u64 address, struct place *p)
{
	struct mm_struct *mm = current->mm;
	struct vm_area_struct *vma;

	guard(mmap_read_lock)(mm);
	vma = find_vma(mm, address);
	if (!vma || vma->vm_start > address)
		return -EFAULT;
	p->start = vma->vm_start;
	p->end = vma->vm_end;
	p->offset = (u64)vma->vm_pgoff << PAGE_SHIFT;
	p->file = vma->vm_file ? get_file(vma->vm_file) : NULL;
	return 0;
}

static void forget(struct lesson *l)
{
	if (!IS_ERR_OR_NULL(l->program))
		fput(l->program);
	kvfree(l);
}

static unsigned int weight(const struct lesson *l)
{
	return max(l->count, LESSON_LEAST);
}

/* Which container we work for. All that a container has started inside itself is still the same container. */
static const struct pid_namespace *whose(void)
{
	const struct pid_namespace *ns = task_active_pid_ns(current);

	while (ns->level > 1)
		ns = ns->parent;
	return ns;
}

/* One container gets a quarter of the queue at most, so that there is always a place for others. The lock is held. */
static bool may_wait(const struct lesson *l)
{
	unsigned int own = weight(l);
	const struct lesson *other;

	list_for_each_entry(other, &lessons, list)
		if (other->from == l->from)
			own += weight(other);
	return own <= WAITING_MOST / 4 && waiting + weight(l) <= WAITING_MOST;
}

static int teach(struct lesson *l, const struct file *program)
{
	/* The service reads it no matter whether the container may. */
	const struct path path = { .mnt = ready->f_path.mnt, .dentry = program->f_path.dentry };

	l->program = dentry_open(&path, O_RDONLY, current_cred());
	if (IS_ERR(l->program))
		return PTR_ERR(l->program);
	scoped_guard(spinlock, &lock) {
		if (!may_wait(l))
			return -EAGAIN;
		list_add_tail(&l->list, &lessons);
		waiting += weight(l);
	}
	wake_up_interruptible(&arrived);
	return 0;
}

static struct lesson *new_lesson(u32 count)
{
	struct lesson *l = kvmalloc(struct_size(l, places, count), GFP_KERNEL_ACCOUNT);

	if (l) {
		l->count = count;
		l->program = NULL;
		l->from = whose();
	}
	return l;
}

/* The first of the addresses and all others that are in the same mapping. They become zeros. */
static long learn_file(u64 *address, u32 count)
{
	struct lesson *l;
	struct place p;
	u32 i, n = 0;
	long err = find_place(*address, &p);

	if (err) {
		*address = 0;
		return err;
	}
	/* As much memory as it needs: the lesson may have to wait. */
	for (i = 0; i < count; i++)
		n += address[i] >= p.start && address[i] < p.end;
	l = new_lesson(n);
	if (!l) {
		err = -ENOMEM;
		goto put;
	}
	for (i = 0, n = 0; i < count; i++) {
		if (address[i] < p.start || address[i] >= p.end)
			continue;
		if (address[i] - p.start + p.offset <= U32_MAX)
			l->places[n++] = address[i] - p.start + p.offset;
		address[i] = 0;
	}
	l->count = n;
	err = p.file && n ? read_contents(p.file, &l->contents) : -ENOENT;
	if (!err)
		err = teach(l, p.file);
	if (err)
		forget(l);
put:
	if (p.file)
		fput(p.file);
	return err;
}

/*
 * When the folder is full, the service throws out what has not been read for long. Containers read through a mount that
 * can't note the time, and Linux itself would do it once a day, too seldom to tell a libc from a program that ran once.
 */
static void note_reading(const struct file *file)
{
	if (home && abs(ktime_get_real_seconds() - inode_get_atime_sec(file_inode(file))) > 60)
		touch_atime(&(struct path) { .mnt = home, .dentry = file->f_path.dentry });
}

/* What we remember has turned out to be of no use. Whoever needs these contents will ask the service again. */
static void ask_again(const struct x86_contents *c, const char *name)
{
	struct known *k;

	guard(spinlock)(&lock);
	k = recall(c);
	if (k && !strcmp(k->ready, name))
		drop(k);
}

/* Copies the name. If nobody has asked about these contents yet, asks the service. */
static int find_ready(const struct file *program, const struct x86_contents *c, char *name, size_t size)
{
	struct lesson *l;
	int err;

	scoped_guard(spinlock, &lock) {
		const struct known *k = recall(c);

		if (k)
			return strscpy(name, k->ready, size) > 0 ? 0 : -ENOENT;
	}
	l = new_lesson(0);
	if (!l)
		return -ENOMEM;
	l->contents = *c;
	err = remember(c, "") ?: teach(l, program);
	if (err) {
		forget(l);
		ask_again(c, "");
	}
	return -ENOENT;
}

static long open_ready(u64 address)
{
	char name[sizeof_field(struct x86_lesson, ready)];
	struct x86_contents contents;
	struct place p;
	struct file *file;
	long err;

	if (!ready)
		return -ENOENT;
	err = find_place(address, &p);
	if (err)
		return err;
	if (!p.file)
		return -ENOENT;
	err = read_contents(p.file, &contents) ?: find_ready(p.file, &contents, name, sizeof(name));
	fput(p.file);
	if (err)
		return err;
	/* A container can hold a lease on this file, and a program is waiting. It will do without ready code rather than wait for 45 s. */
	file = file_open_root(&ready->f_path, name, O_RDONLY | O_NOFOLLOW | O_NONBLOCK, 0);
	if (IS_ERR(file)) {
		if (PTR_ERR(file) == -ENOENT) /* the service has made room for something else */
			ask_again(&contents, name);
		return PTR_ERR(file);
	}
	note_reading(file);
	err = receive_fd(file, NULL, O_CLOEXEC);
	fput(file);
	return err;
}

/* Not the same open file for all: its flags, locks and leases would be common to all containers and would outlive them. */
static long open_spare(void)
{
	struct file *file;
	long err;

	if (!spare)
		return -ENOENT;
	file = dentry_open(&spare->f_path, O_RDONLY, current_cred());
	if (IS_ERR(file))
		return PTR_ERR(file);
	err = receive_fd(file, NULL, O_CLOEXEC);
	fput(file);
	return err;
}

static long learn(const struct x86_lesson *r)
{
	u64 *places;
	u32 i;

	if (!ready)
		return -ENOENT;
	if (!r->count || r->count > PLACES_MOST)
		return -EINVAL;
	places = kvmalloc_array(r->count, sizeof(*places), GFP_KERNEL_ACCOUNT);
	if (!places)
		return -ENOMEM;
	if (copy_from_user(places, u64_to_user_ptr(r->places), r->count * sizeof(*places))) {
		kvfree(places);
		return -EFAULT;
	}
	for (i = 0; i < r->count && !fatal_signal_pending(current); i++) {
		if (places[i] && learn_file(places + i, r->count - i) == -ENOMEM)
			break;
		cond_resched();
	}
	kvfree(places);
	return 0;
}

static struct lesson *take(void)
{
	struct lesson *l;

	guard(spinlock)(&lock);
	l = list_first_entry_or_null(&lessons, struct lesson, list);
	if (l) {
		list_del(&l->list);
		waiting -= weight(l);
	}
	return l;
}

static long next_lesson(struct x86_lesson *r, struct x86_lesson __user *arg)
{
	struct lesson *l;
	long err = wait_event_interruptible(arrived, (l = take()));

	if (err)
		return err;
	r->count = min(r->count, l->count);
	r->contents = l->contents;
	err = -EFAULT;
	if (!copy_to_user(u64_to_user_ptr(r->places), l->places, r->count * sizeof(u32))) {
		err = receive_fd(l->program, NULL, O_CLOEXEC);
		r->program = err;
		if (err >= 0)
			err = copy_to_user(arg, r, sizeof(*r)) ? -EFAULT : 0;
	}
	forget(l);
	return err;
}

/* If this is true before the service reads a program and after that, it has read what the counter stands for. */
static long same(const struct x86_lesson *r)
{
	CLASS(fd, f)(r->program);
	struct x86_contents now;
	int err;

	if (!ready || fd_empty(f))
		return -EBADF;
	smp_mb();
	err = read_contents(fd_file(f), &now);
	if (err)
		return err;
	return same_contents(&now, &r->contents) && !any_pinned(fd_file(f)->f_mapping) ? 0 : -ESTALE;
}

static long know(struct x86_lesson *r)
{
	r->ready[sizeof(r->ready) - 1] = 0;
	return strchr(r->ready, '/') ? -EINVAL : remember(&r->contents, r->ready);
}

/*
 * Who has asked for lessons first. It starts before Docker, but it may die, and then the place is free for a second. So we also
 * look where the process lives: a container has processes of its own, whatever its rights.
 */
static struct file *service;

static long door(struct file *file, unsigned int cmd, unsigned long arg)
{
	struct x86_lesson r;
	struct file *other;

	switch (cmd) {
	case X86_OPEN:
		return open_ready(arg);
	case X86_SPARE:
		return open_spare();
	case X86_ORDER:
		return order && translated(current->mm);
	}
	if (cmd == X86_NEXT || cmd == X86_SAME || cmd == X86_KNOW) {
		if (!capable(CAP_SYS_ADMIN) || !task_is_in_init_pid_ns(current))
			return -EPERM;
		other = cmpxchg(&service, NULL, file);
		if (other && other != file)
			return -EBUSY;
	} else if (cmd != X86_LEARN) {
		return -ENOTTY;
	}
	if (copy_from_user(&r, (void __user *)arg, sizeof(r)))
		return -EFAULT;
	switch (cmd) {
	case X86_LEARN:
		return learn(&r);
	case X86_NEXT:
		return next_lesson(&r, (void __user *)arg);
	case X86_SAME:
		return same(&r);
	case X86_KNOW:
		return know(&r);
	}
	return -ENOTTY;
}

static int door_release(struct inode *inode, struct file *file)
{
	cmpxchg(&service, file, NULL);
	return 0;
}

static __poll_t door_poll(struct file *file, struct poll_table_struct *table)
{
	/* A million of those who only wait would make every lesson wake them all. */
	if (!capable(CAP_SYS_ADMIN))
		return EPOLLERR;
	poll_wait(file, &arrived, table);
	return list_empty_careful(&lessons) ? 0 : EPOLLIN | EPOLLRDNORM;
}

static const struct proc_ops door_ops = {
	.proc_ioctl = door,
	.proc_poll = door_poll,
	.proc_release = door_release,
	.proc_lseek = noop_llseek,
};

/* A mount that nobody else can see or change. */
static struct vfsmount *mount_apart(const char *name, struct path *path)
{
	struct vfsmount *mnt;
	int err = kern_path(name, LOOKUP_FOLLOW, path);

	if (err)
		return ERR_PTR(err);
	mnt = clone_private_mount(path);
	if (IS_ERR(mnt))
		path_put(path);
	return mnt;
}

/* Through a read-only mount of its own, so that no container can write there, even with a descriptor in hand. */
static struct file *open_guarded(const char *name, int flags)
{
	struct vfsmount *mnt;
	struct path path;
	struct file *file;

	if (!name)
		return NULL;
	mnt = mount_apart(name, &path);
	file = ERR_CAST(mnt);
	if (!IS_ERR(mnt)) {
		mnt->mnt_flags |= MNT_READONLY | MNT_NOSUID | MNT_NODEV;
		file = dentry_open(&(struct path){ .mnt = mnt, .dentry = path.dentry }, O_RDONLY | flags, current_cred());
		if (IS_ERR(file))
			kern_unmount(mnt);
		path_put(&path);
	}
	if (!IS_ERR(file))
		return file;
	pr_warn("%s: %pe\n", name, file);
	return NULL;
}

static void close_guarded(struct file *file)
{
	struct vfsmount *mnt;

	if (!file)
		return;
	mnt = file->f_path.mnt;
	fput(file);
	kern_unmount(mnt);
}

/* It does no harm to go without it. */
static struct vfsmount *open_home(void)
{
	struct vfsmount *mnt;
	struct path path;

	if (!ready)
		return NULL;
	mnt = mount_apart(ready_path, &path);
	if (IS_ERR(mnt))
		return NULL;
	mnt->mnt_flags &= ~(MNT_NOATIME | MNT_NODIRATIME | MNT_RELATIME);
	path_put(&path);
	return mnt;
}

static void find(struct tracepoint *tp, void *data)
{
	if (!strcmp(tp->name, "sched_switch"))
		tp_switch = tp;
	else if (!strcmp(tp->name, "sched_process_exec"))
		tp_exec = tp;
}

static int hotplug;

static void stop_following(void)
{
	if (!order)
		return;
	tracepoint_probe_unregister(tp_exec, on_exec, NULL);
	tracepoint_probe_unregister(tp_switch, on_switch, NULL);
	tracepoint_synchronize_unregister();
	unregister_syscore(&wake);
	cpuhp_remove_state(hotplug);
}

/* Without the order the translator still works, only slower. */
static int start_following(void)
{
	int err;

	check_trace_callback_type_sched_switch(on_switch);
	check_trace_callback_type_sched_process_exec(on_exec);

	scoped_guard(irqsave) {
		plain = read_sysreg(actlr_el1) & ~ACTLR_ENTSO;
		write_sysreg(plain | ACTLR_ENTSO, actlr_el1);
		isb();
		order = read_sysreg(actlr_el1) & ACTLR_ENTSO;
		forget_order(NULL);
	}
	if (!order || !tp_switch || !tp_exec)
		return -ENODEV;
	hotplug = cpuhp_setup_state(CPUHP_AP_ONLINE_DYN, "geckon:x86", on_cpu, on_cpu);
	if (hotplug < 0)
		return hotplug;
	register_syscore(&wake);
	err = tracepoint_probe_register(tp_switch, on_switch, NULL);
	if (!err) {
		err = tracepoint_probe_register(tp_exec, on_exec, NULL);
		if (!err)
			return 0;
		tracepoint_probe_unregister(tp_switch, on_switch, NULL);
		tracepoint_synchronize_unregister();
	}
	unregister_syscore(&wake);
	cpuhp_remove_state(hotplug);
	return err;
}

static void stop_lowering(void)
{
	if (lowering) {
		tracepoint_probe_unregister(tp_exec, on_spare, NULL);
		tracepoint_synchronize_unregister();
	}
	close_guarded(spare);
}

/* Without it QEMU still works, only not with every program. */
static int start_lowering(void)
{
	int err;

	check_trace_callback_type_sched_process_exec(on_spare);
	spare = open_guarded(spare_path, 0);
	if (!spare)
		return -ENOENT;
	err = tp_exec ? tracepoint_probe_register(tp_exec, on_spare, NULL) : -ENODEV;
	lowering = !err;
	if (err)
		pr_warn("addresses of %s stay high: %pe\n", spare_path, ERR_PTR(err));
	return err;
}

static int __init geckon_x86_init(void)
{
	int err;

	/* All programs have the same list of facts. */
	for (at_flags = 0; at_flags < AT_VECTOR_SIZE && current->mm->saved_auxv[at_flags] != AT_FLAGS; at_flags += 2)
		;
	if (++at_flags >= AT_VECTOR_SIZE)
		return -ENODEV;
	for_each_kernel_tracepoint(find, NULL);
	err = start_lowering();
	if (!order && !ready_path) {
		if (err)
			stop_lowering();
		return err;
	}
	if (order) {
		err = start_following();
		order = !err;
		if (err)
			pr_warn("no memory order of Intel: %pe\n", ERR_PTR(err));
	}
	ready = open_guarded(ready_path, O_DIRECTORY);
	home = open_home();
	entry = proc_create("geckon-x86", 0444, NULL, &door_ops);
	if (entry)
		return 0;
	close_guarded(ready);
	kern_unmount(home);
	stop_following();
	stop_lowering();
	return -ENOMEM;
}
module_init(geckon_x86_init);

static void __exit geckon_x86_exit(void)
{
	struct lesson *l;

	proc_remove(entry);
	stop_following();
	stop_lowering();
	while ((l = take()))
		forget(l);
	drop_all();
	close_guarded(ready);
	kern_unmount(home);
}
module_exit(geckon_x86_exit);

MODULE_DESCRIPTION("Memory order, addresses and ready code for programs for Intel");
MODULE_LICENSE("GPL");
