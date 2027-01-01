// SPDX-License-Identifier: GPL-2.0-only
/*
 * What Redis does when there is nothing to do: twenty idle ones take a sixth of a processor.
 *
 * Ten times a second Redis counts its own memory for INFO. Versions 7.4 to 8.2 and Valkey 8.0 ask their allocator for every number by
 * a name that they put together as text, and that is nine tenths of all the work of an idle server. But if it has read and written
 * nothing and has hardly worked since the last count, there is nothing new to count. So we put a breakpoint (uprobe) on the
 * function and return from it at once. Every tick still comes in time and does everything else, guests notice nothing.
 *
 * What may be old then: the numbers of the allocator and the resident size in INFO and MEMORY STATS of a server that has been silent.
 * They are at most a second old, after a longer silence at most half as old as the silence, and never older than ten seconds.
 * used_memory is always exact, Redis keeps it apart. The first command makes the next tick count again.
 *
 * We find the function in the symbols of the program when the program starts. No symbols, no such function: nothing changes.
 */
#include <linux/binfmts.h>
#include <linux/elf.h>
#include <linux/file.h>
#include <linux/hash.h>
#include <linux/module.h>
#include <linux/sched.h>
#include <linux/sched/signal.h>
#include <linux/tracepoint.h>
#include <linux/uprobes.h>
#include <linux/workqueue.h>

static char *names[8] = { "redis-server", "redis-sentinel", "valkey-server" };
static unsigned int names_count = 3;
module_param_array(names, charp, &names_count, 0444);
MODULE_PARM_DESC(names, "Programs in which we look for the function");

static unsigned int rest = 1000;
module_param(rest, uint, 0644);
MODULE_PARM_DESC(rest, "Milliseconds between two counts of the memory that nobody has touched, 0 lets Redis count at every tick");

static unsigned int lull = 10000;
module_param(lull, uint, 0644);
MODULE_PARM_DESC(lull, "The same after a long silence");

static unsigned long counts, skips;
module_param(counts, ulong, 0444);
module_param(skips, ulong, 0444);

/* What we know about the last count of a server. */
struct habit {
	pid_t tid;			/* its thread, */
	u64 born;			/* unless another one has got the number since */
	u64 counted, changed;		/* when it was, and when the server did something for the last time, in ns */
	u64 calls, spent;		/* what the whole server had read, written and worked by then */
};

static struct habit habits[256];
static DEFINE_RAW_SPINLOCK(lock);

static struct habit *habit_of(const struct task_struct *task)
{
	unsigned int first = hash_32(task->pid, ilog2(ARRAY_SIZE(habits))), i;
	struct habit *oldest = &habits[first];

	for (i = 0; i < 8; i++) {
		struct habit *habit = &habits[(first + i) % ARRAY_SIZE(habits)];

		if (habit->tid == task->pid && habit->born == task->start_time)
			return habit;
		if (habit->counted < oldest->counted)
			oldest = habit;
	}
	*oldest = (struct habit){ .tid = task->pid, .born = task->start_time };
	return oldest;
}

static struct program {
	struct inode *inode;		/* we hold its file system too, see hold() */
	struct timespec64 changed;	/* what is in the file was read then */
	struct uprobe *uprobe;
	u64 since;			/* we have been waiting for it to count its memory */
	bool seen;			/* and it has */
} programs[8];				/* an image has the same file in all its containers */

static struct uprobe_consumer consumers[ARRAY_SIZE(programs)];
static DEFINE_MUTEX(programs_lock);
static struct workqueue_struct *queue;

/* Redis is about to count its memory: void cronUpdateMemoryStats(void). */
static int census(struct uprobe_consumer *self, struct pt_regs *regs, u64 *data)
{
	u64 now = ktime_get_ns(), calls = 0, spent = 0, age, enough = READ_ONCE(rest) * (u64)NSEC_PER_MSEC;
	struct task_struct *thread;
	struct habit *habit;
	bool skip;

	WRITE_ONCE(programs[self - consumers].seen, true);
	/* Some versions read, write and free memory in other threads. */
	rcu_read_lock();
	for_each_thread(current, thread) {
		calls += READ_ONCE(thread->ioac.syscr) + READ_ONCE(thread->ioac.syscw);
		spent += READ_ONCE(thread->se.sum_exec_runtime);
	}
	rcu_read_unlock();

	raw_spin_lock_irq(&lock);
	habit = habit_of(current);
	age = now - habit->counted;
	/* The count itself reads /proc/self/stat once and takes a millisecond or two. */
	if (calls != habit->calls || spent - habit->spent > 5 * NSEC_PER_MSEC + age / 32)
		habit->changed = now;
	if (enough)
		enough = clamp((now - habit->changed) / 2, enough, max(enough, READ_ONCE(lull) * (u64)NSEC_PER_MSEC));
	skip = habit->changed != now && age < enough;
	if (skip) {
		skips++;
	} else {
		habit->counted = now;
		habit->calls = calls + 1;
		habit->spent = spent;
		counts++;
	}
	raw_spin_unlock_irq(&lock);
	if (skip)
		instruction_pointer_set(regs, procedure_link_pointer(regs));
	return 0;
}

static struct uprobe_consumer consumers[] = { [0 ... ARRAY_SIZE(programs) - 1] = { .handler = census } };

/*
 * The file of an image behind the program, or NULL: a server from a volume, from memory or from the Mac can count its memory as often
 * as it likes. A file system may go as soon as nobody has it mounted, no matter who still holds a file there, so we hold it as well.
 * The program that has just started keeps it alive until then.
 */
static struct inode *hold(struct file *file)
{
	struct inode *inode = d_real_inode(file->f_path.dentry);

	if (inode == file_inode(file) || !inode->i_sb->s_bdev || !igrab(inode))
		return NULL;
	atomic_inc(&inode->i_sb->s_active);
	return inode;
}

static void drop(struct inode *inode)
{
	struct super_block *home = inode ? inode->i_sb : NULL;

	iput(inode);
	if (home)
		deactivate_super(home);
}

static void forget(struct program *program)
{
	if (program->uprobe) {
		uprobe_unregister_nosync(program->uprobe, &consumers[program - programs]);
		uprobe_unregister_sync();
	}
	drop(program->inode);
	*program = (struct program){};
}

/*
 * While we hold the file, an image that has been removed keeps its place on the disk, and the disk cannot be made read-only when
 * the machine stops. So we let go of it as soon as nobody runs it.
 */
static void part(struct work_struct *unused);
static DECLARE_DELAYED_WORK(parting, part);
static unsigned long pause;

static void look_soon(void)
{
	WRITE_ONCE(pause, HZ / 10);
	mod_delayed_work(queue, &parting, HZ / 10);
}

static void part(struct work_struct *unused)
{
	unsigned long next = 2 * READ_ONCE(pause);
	bool more = false;
	int i;

	mutex_lock(&programs_lock);
	for (i = 0; i < ARRAY_SIZE(programs); i++) {
		struct program *program = &programs[i];

		if (program->inode && !mapping_mapped(program->inode->i_mapping))
			forget(program);
		/* A breakpoint needs a page of memory under the code. Memory of a device or of the host may have none. */
		if (program->uprobe && !READ_ONCE(program->seen) && ktime_get_ns() - program->since > 3 * NSEC_PER_SEC) {
			pr_warn("geckon_pulse: a server runs, but does not count its memory where we wait for it\n");
			program->seen = true;
		}
		more |= !!program->inode;
	}
	mutex_unlock(&programs_lock);
	WRITE_ONCE(pause, next);
	if (more && next < 10 * HZ)
		queue_delayed_work(queue, &parting, next);
}

static bool get(struct file *file, void *to, size_t size, loff_t at)
{
	return kernel_read(file, to, size, &at) == size;
}

/* Where in the file the function begins, 0 if there is no such function. The file is somebody else's, so we believe nothing in it. */
static loff_t function_in(struct file *file, const char *name)
{
	const size_t length = strlen(name) + 1, step = PAGE_SIZE - 32, chunk = rounddown(PAGE_SIZE, sizeof(struct elf64_sym));
	struct elf64_shdr symbols = {}, strings;
	struct elf64_hdr head;
	struct elf64_phdr part;
	char *page = NULL, *found;
	u64 at, address = 0;
	loff_t offset = 0;
	u32 word = 0;
	int i, n;

	if (!get(file, &head, sizeof(head), 0) || memcmp(head.e_ident, ELFMAG, SELFMAG) || head.e_ident[EI_CLASS] != ELFCLASS64 ||
	    head.e_machine != EM_AARCH64 || head.e_shentsize != sizeof(symbols) || head.e_phentsize != sizeof(part))
		return 0;
	for (i = 0; i < head.e_shnum && symbols.sh_type != SHT_SYMTAB; i++)
		if (!get(file, &symbols, sizeof(symbols), head.e_shoff + i * sizeof(symbols)))
			return 0;
	if (symbols.sh_type != SHT_SYMTAB || symbols.sh_link >= head.e_shnum || symbols.sh_size > SZ_64M ||
	    !get(file, &strings, sizeof(strings), head.e_shoff + symbols.sh_link * sizeof(strings)) || strings.sh_size > SZ_64M)
		return 0;
	page = kmalloc(PAGE_SIZE, GFP_KERNEL);
	if (!page)
		return 0;
	/* First the name, each piece begins with the end of the one before. */
	for (at = 0; at < strings.sh_size && !word; at += step) {
		loff_t from = strings.sh_offset + at;

		n = kernel_read(file, page, min_t(u64, PAGE_SIZE, strings.sh_size - at), &from);
		if (n <= 0)
			break;
		for (found = page; found + length < page + n; found++) {
			if (!*found && !memcmp(found + 1, name, length)) {
				word = at + (found - page) + 1;
				break;
			}
		}
	}
	/* Then the symbol with this name. */
	for (at = 0; word && at < symbols.sh_size && !address; at += chunk) {
		const struct elf64_sym *symbol = (void *)page;
		loff_t from = symbols.sh_offset + at;

		n = kernel_read(file, page, min_t(u64, chunk, symbols.sh_size - at), &from);
		if (n <= 0)
			break;
		for (i = 0; i < n / sizeof(*symbol); i++)
			if (symbol[i].st_name == word && ELF64_ST_TYPE(symbol[i].st_info) == STT_FUNC && symbol[i].st_size)
				address = symbol[i].st_value;
	}
	for (i = 0; address && i < head.e_phnum && get(file, &part, sizeof(part), head.e_phoff + i * sizeof(part)); i++)
		if (part.p_type == PT_LOAD && part.p_flags & PF_X && address >= part.p_vaddr && address - part.p_vaddr < part.p_filesz)
			offset = address - part.p_vaddr + part.p_offset;
	kfree(page);
	return offset;
}

struct meeting {
	struct work_struct work;
	struct file *file;
};

static void meet(struct work_struct *work)
{
	struct meeting *meeting = container_of(work, struct meeting, work);
	struct inode *inode = hold(meeting->file);
	struct program *program = NULL;
	struct timespec64 changed;
	static unsigned int next;
	struct uprobe *uprobe;
	loff_t offset;
	int i;

	if (!inode)
		goto gone;
	mutex_lock(&programs_lock);
	changed = inode_get_ctime(inode);
	for (i = 0; i < ARRAY_SIZE(programs); i++) {
		if (programs[i].inode == inode) {
			if (timespec64_equal(&programs[i].changed, &changed))
				goto known;
			program = &programs[i];	/* built anew in the same file: the function may be elsewhere now */
			break;
		}
		if (!programs[i].inode)
			program = &programs[i];
	}
	if (!program)
		program = &programs[next++ % ARRAY_SIZE(programs)];
	forget(program);
	offset = function_in(meeting->file, "cronUpdateMemoryStats");
	/*
	 * A container that writes into its program gets a copy of it, and we may have read that one. But the breakpoint would go into
	 * the file of the image, that is into all the other containers.
	 */
	if (d_real_inode(meeting->file->f_path.dentry) != inode)
		goto known;
	uprobe = offset > 0 ? uprobe_register(inode, offset, 0, &consumers[program - programs]) : NULL;
	program->uprobe = IS_ERR(uprobe) ? NULL : uprobe;
	program->changed = changed;
	program->inode = inode;
	program->since = ktime_get_ns();
	inode = NULL;
	pr_info("geckon_pulse: %pD counts its memory at %lld: %s\n", meeting->file, offset,
		program->uprobe ? "not every time any more" : "leave it alone");
known:
	mutex_unlock(&programs_lock);
	drop(inode);
	look_soon();
gone:
	fput(meeting->file);
	kfree(meeting);
}

static bool listed(const struct task_struct *task)
{
	unsigned int i;

	for (i = 0; i < names_count; i++)
		if (!strncmp(task->comm, names[i], TASK_COMM_LEN - 1))
			return true;
	return false;
}

/* A program has started. Reading its file takes a while, so somebody else does it. */
static void started(void *unused, struct task_struct *task, pid_t old, struct linux_binprm *program)
{
	struct meeting *meeting = listed(task) ? kmalloc(sizeof(*meeting), GFP_NOWAIT) : NULL;

	if (!meeting)
		return;
	meeting->file = get_file(program->file);
	INIT_WORK(&meeting->work, meet);
	queue_work(queue, &meeting->work);
}

static void ended(void *unused, struct task_struct *task, bool last)
{
	if (listed(task->group_leader))
		look_soon();
}

static struct {
	const char *name;
	void *probe;
	struct tracepoint *point;
} events[] = { { "sched_process_exec", started }, { "sched_process_exit", ended } };

static void find(struct tracepoint *point, void *unused)
{
	int i;

	for (i = 0; i < ARRAY_SIZE(events); i++)
		if (!strcmp(point->name, events[i].name))
			events[i].point = point;
}

static void leave(void)
{
	int i;

	for (i = 0; i < ARRAY_SIZE(events); i++)
		if (events[i].point)
			tracepoint_probe_unregister(events[i].point, events[i].probe, NULL);
	tracepoint_synchronize_unregister();
	flush_workqueue(queue);
	cancel_delayed_work_sync(&parting);
	destroy_workqueue(queue);
	for (i = 0; i < ARRAY_SIZE(programs); i++)
		forget(&programs[i]);
}

static int __init geckon_pulse_init(void)
{
	int i, bad;

	queue = alloc_workqueue("geckon_pulse", WQ_UNBOUND, 0);
	if (!queue)
		return -ENOMEM;
	for_each_kernel_tracepoint(find, NULL);
	for (i = 0; i < ARRAY_SIZE(events); i++) {
		bad = events[i].point ? tracepoint_probe_register(events[i].point, events[i].probe, NULL) : -ENOENT;
		if (bad) {
			while (i < ARRAY_SIZE(events))
				events[i++].point = NULL;
			leave();
			return bad;
		}
	}
	return 0;
}
module_init(geckon_pulse_init);
module_exit(leave);

MODULE_DESCRIPTION("Less work for a Redis that has nothing to do");
MODULE_LICENSE("GPL");
