// SPDX-License-Identifier: GPL-2.0-only
/*
 * Waking a virtual CPU that sleeps in WFI costs the host a thread switch, tens of microseconds.
 * So when interrupts have been coming close together, look out for the next one for a moment
 * before going to sleep. A quiet system never does this.
 *
 * Other CPUs call the one that looks out through memory. An interrupt between CPUs has to go through
 * the hypervisor and costs microseconds at both ends. x86 has TIF_POLLING_NRFLAG for this, arm64 has not.
 */
#include <linux/bottom_half.h>
#include <linux/cpuidle.h>
#include <linux/futex.h>
#include <linux/hash.h>
#include <linux/irq.h>
#include <linux/kallsyms.h>
#include <linux/module.h>
#include <linux/percpu.h>
#include <linux/sched.h>
#include <linux/sched/clock.h>
#include <linux/sched/idle.h>
#include <linux/vmalloc.h>
#include <asm/arch_timer.h>
#include <asm/barrier.h>
#include <asm/sysreg.h>
#include "../kernel/sched/sched.h"	/* struct sched_class, WF_SYNC */
#include "geckon_idle.h"

static unsigned int limit = 100;
module_param(limit, uint, 0644);
MODULE_PARM_DESC(limit, "Longest watch in microseconds, 0 turns it off");

static unsigned int pays = 10;
module_param(pays, uint, 0644);
MODULE_PARM_DESC(pays, "What a sleep that didn't happen saves, in microseconds: watches in vain may not cost more than all of these");

static bool memory = true;
module_param(memory, bool, 0644);
MODULE_PARM_DESC(memory, "Call a CPU that looks out through memory, not with an interrupt");

static unsigned int stay = 768;
module_param(stay, uint, 0644);
MODULE_PARM_DESC(stay, "Run a woken task after its waker if the waker is less busy than this, out of 1024, 0 turns it off");

static unsigned int soon = 50;
module_param(soon, uint, 0644);
MODULE_PARM_DESC(soon, "and if it usually falls asleep within so many microseconds, 0 always believes that it will");

static unsigned int at_once = 1500;
module_param(at_once, uint, 0644);
MODULE_PARM_DESC(at_once, "The same if the other CPU is awake and looks out, but for tasks that never run longer than so many nanoseconds");

static unsigned int bulk = 16384;
module_param(bulk, uint, 0644);
MODULE_PARM_DESC(bulk, "Allow a millisecond instead when it reads or writes so many bytes at once, 0 never does");

static unsigned int futexes = 15;
module_param(futexes, uint, 0644);
MODULE_PARM_DESC(futexes, "The same for a thread woken through a futex, but within so many microseconds, 0 never does");

static unsigned int calm = 512;
module_param(calm, uint, 0644);
MODULE_PARM_DESC(calm, "Run a woken task on the waker's CPU while that is less busy than this, out of 1024, 0 turns it off");

static unsigned int go = 200;
module_param(go, uint, 0644);
MODULE_PARM_DESC(go, "if the waker usually falls asleep within so many microseconds after that");

static unsigned int brief = 50;
module_param(brief, uint, 0644);
MODULE_PARM_DESC(brief, "and the woken task usually runs no longer than so many");

static unsigned int locks = 10;
module_param(locks, uint, 0644);
MODULE_PARM_DESC(locks, "The same at any load for threads that wait for each other's lock, but within so many microseconds, 0 never does");

static bool doze = true;
module_param(doze, bool, 0644);
MODULE_PARM_DESC(doze, "Stand still while looking out instead of running at full speed");

/*
 * How long to look out the next time, and what this CPU has saved so far, both in ticks of the counter. Every short sleep would
 * have been worth a watch, and a watch in vain is paid from these savings. Without them the watches of a project that is
 * always busy a little took a quarter of all its CPU time.
 */
static DEFINE_PER_CPU(struct { u32 window; s32 saved; }, outlook);

static u64 ticks(unsigned int microseconds)
{
	return (u64)microseconds * arch_timer_get_cntfrq() / USEC_PER_SEC;
}

static bool too_long(u64 begin, unsigned int microseconds)
{
	return __arch_counter_get_cntvct() - begin > ticks(microseconds);
}

enum { AWAKE, LOOKING, CALLED, ASLEEP };
static DEFINE_PER_CPU_SHARED_ALIGNED(atomic_t, state);

/* ---- calls through memory ---- */
static void (*send_interrupt)(struct irq_data *d, const struct cpumask *mask);

/*
 * Takes the place of the interrupt controller's function. The caller has already written down what it wants.
 * Number 0 asks to reschedule and 1 to run functions, and the idle loop does both on its way out.
 */
static void call_cpu(struct irq_data *d, const struct cpumask *mask)
{
	if (d->hwirq < 2 && cpumask_weight(mask) == 1 && READ_ONCE(memory)) {
		int was;

		smp_mb();	/* What it wants comes before the look at the state, pairs with atomic_xchg() in look_away() */
		was = atomic_cmpxchg(per_cpu_ptr(&state, cpumask_first(mask)), LOOKING, CALLED);
		if (was == LOOKING || was == CALLED)
			return;
	}
	send_interrupt(d, mask);
}

/* Interrupt number 1 of the controller is the function call between CPUs. */
static void __init take_calls(void)
{
	unsigned int irq;

	for (irq = 1; irq < 64; irq++) {
		struct irq_data *d = irq_get_irq_data(irq);

		if (d && d->hwirq == 1 && d->chip && d->chip->ipi_send_mask) {
			send_interrupt = d->chip->ipi_send_mask;
			smp_store_release(&d->chip->ipi_send_mask, call_cpu);
			return;
		}
	}
	pr_warn("geckon_idle: no interrupts between CPUs, calls through memory are off\n");
}

/* ---- where a woken task runs ---- */
static int (*select_cpu)(struct task_struct *task, int last, int flags);
static void (*yield_cpu)(struct rq *rq);

/*
 * A server that has answered one client may well turn to the next one, and then one of the two has to wait here while
 * other CPUs are free. That can cost a time slice, about as much as thirty good guesses save, so nobody is believed
 * who goes on more often than once in thirty times. Once doesn't count: the host may just have taken this CPU away.
 * Nothing guards the table: two tasks that share an entry only spoil each other's guess.
 */
#define ODDS 30
/*
 * A futex doesn't say whether its waker is about to wait, and whoever unlocks a mutex mostly goes on. So this waker isn't
 * believed until it has fallen asleep soon so many times in a row.
 */
#define PROOF 8
static struct habit {
	pid_t pid;
	int doubts;			/* up by ODDS each time that it went on, else down by one */
	int works;			/* the same for doing more than taking a message and answering it, see at_once */
	const struct task_struct *whom;	/* it has woken the last time */
	u64 ran;			/* the CPU time that it had used by then */
	u64 gave;			/* and when it gave the CPU away without sleeping, 0 if it has not */
	unsigned long slept;		/* and how often it had fallen asleep */
} habits[2][256];	/* with a pipe or a socket, with a futex */

static struct habit *habit_of(const struct task_struct *task, bool futex)
{
	return &habits[futex][hash_32(task->pid, 8)];
}

static bool often_goes_on(const struct task_struct *task, bool futex)
{
	const struct habit *habit = habit_of(task, futex);

	return habit->pid == task->pid && habit->doubts > ODDS;
}

static bool only_talks(const struct task_struct *task, bool futex)
{
	const struct habit *habit = habit_of(task, futex);

	return habit->pid == task->pid && habit->works <= ODDS;
}

static void count(int *times, bool went_on)
{
	*times = went_on ? min(*times + ODDS, 2 * ODDS) : max(*times - 1, 0);
}

/* What has just been copied is still in this CPU's cache, so a lot of it is worth a longer wait. */
static bool copies_a_lot(const struct task_struct *task)
{
	const struct pt_regs *regs = task_pt_regs(task);
	unsigned int many = READ_ONCE(bulk);

	return many && (regs->syscallno == __NR_read || regs->syscallno == __NR_write) && regs->regs[2] >= many;
}

static u64 used_by(const struct task_struct *task)
{
	return task->se.sum_exec_runtime + sched_clock() - task->se.exec_start;
}

static void learn(const struct task_struct *waker, const struct task_struct *task, bool futex)
{
	struct habit *habit = habit_of(waker, futex);
	u64 ran = used_by(waker);
	s64 most = (futex ? READ_ONCE(futexes) : max(READ_ONCE(soon), copies_a_lot(waker) ? 1000U : 0)) * (s64)NSEC_PER_USEC;
	s64 times = waker->nvcsw - habit->slept, spent, least = READ_ONCE(at_once);

	if (habit->gave)
		spent = habit->gave - habit->ran;
	else if (times)	/* This go began at prev_sum_exec_runtime and has nothing to do with the last time. */
		spent = waker->se.prev_sum_exec_runtime - habit->ran;
	else		/* It may write one message in several parts or fill a pipe, but not compute. */
		spent = habit->whom == task ? 2 * (s64)(ran - habit->ran) : S64_MAX;
	times = habit->gave ? 1 : max(times, 1);
	if (habit->pid != waker->pid) {
		habit->pid = waker->pid;
		habit->doubts = futex ? ODDS + PROOF : 0;
		habit->works = ODDS + PROOF;
	} else {
		count(&habit->doubts, spent > most * times);
		count(&habit->works, spent > least * times || ran - waker->se.prev_sum_exec_runtime > least);
	}
	habit->whom = task;
	habit->ran = ran;
	habit->gave = 0;
	habit->slept = waker->nvcsw;
}

/* Whoever waits for another task in a loop of sched_yield() leaves the CPU to it as well as one that sleeps. */
static void give_cpu(struct rq *rq)
{
	struct habit *habit = habit_of(current, true);

	if (habit->pid == current->pid && habit->slept == current->nvcsw && !habit->gave)
		habit->gave = used_by(current);
	yield_cpu(rq);
}

/* The woken task may push its waker off this CPU before that has fallen asleep, so its habit counts just as much. */
static bool soon_asleep(const struct task_struct *waker, const struct task_struct *task, bool futex)
{
	if (!READ_ONCE(soon))
		return !futex;
	learn(waker, task, futex);
	return !often_goes_on(waker, futex) && !often_goes_on(task, futex);
}

static bool wakes_one_by_futex(const struct pt_regs *regs)
{
	unsigned int what = regs->regs[1] & FUTEX_CMD_MASK;

	return regs->syscallno == __NR_futex && (what == FUTEX_WAKE || what == FUTEX_WAKE_BITSET) &&
	       (u32)regs->regs[2] == 1 && in_task() && READ_ONCE(futexes);
}

/*
 * Eight clients that ask one server something every few milliseconds sat on eight CPUs, and each question woke two or three
 * of them, although all of that together is a few percent of one. So whoever is woken runs on the CPU that is awake anyway,
 * as long as this one has little to do and the task on it lets go of it soon. When it gets busier, the work spreads out again.
 * Only tasks that are brief themselves come together: a site may get eight requests at once, and each of its processes works
 * on one for a millisecond.
 *
 * Threads of one program that wait for each other's lock in the kernel, to take memory and to give it back, get only slower
 * by spreading out: at any time one of them works, and the lock travels between the caches. So they stay together at any load.
 * This goes for calls alone. One that has touched new memory waits for the same lock, but then it has work of its own.
 */
static bool same_lock(const struct task_struct *task)
{
	return task->mm && task->mm == current->mm && task->sched_contributes_to_load && !task->in_iowait && !current->in_execve &&
	       in_syscall(task_pt_regs(current)) && in_syscall(task_pt_regs((struct task_struct *)task));
}

/*
 * What a task has done lately. Its whole life says little about that: a server may answer short questions for hours and then
 * get eight long ones at once. Nobody is believed before he has proved it PROOF times, and then as long as ODDS above allow.
 */
struct guess {
	u32 mean;		/* of the last times, in nanoseconds */
	int doubts;		/* up by ODDS each time that it has taken several times longer than allowed, else down by one */
};
static struct lately {
	pid_t pid;
	struct guess work;	/* how long it runs before it falls asleep again */
	struct guess rest;	/* and how long after it has woken somebody */
	u64 ran;		/* the CPU time that it had used when it woke the first one since its last sleep */
	unsigned long slept;	/* and how often it had fallen asleep by then */
} lately[4096];

static struct lately *lately_of(const struct task_struct *task, u64 ran)
{
	struct lately *own = &lately[hash_32(task->pid, 12)];

	if (own->pid != task->pid)
		*own = (struct lately){ task->pid, { 0, ODDS + PROOF }, { 0, ODDS + PROOF }, ran, task->nvcsw };
	return own;
}

static void took(struct guess *guess, u64 nanoseconds, u64 allowed)
{
	guess->mean = (guess->mean * 7ULL + min(nanoseconds, NSEC_PER_SEC)) / 8;
	count(&guess->doubts, nanoseconds > 4 * allowed);
}

static bool fits(const struct guess *guess, u64 allowed)
{
	return guess->mean <= allowed && guess->doubts <= ODDS;
}

/* This one is being woken. It is off its CPU, so its last go is over. */
static bool is_brief(const struct task_struct *task)
{
	struct lately *own = lately_of(task, task->se.sum_exec_runtime);
	u64 allowed = READ_ONCE(brief) * (u64)NSEC_PER_USEC;

	took(&own->work, task->se.sum_exec_runtime - task->se.prev_sum_exec_runtime, allowed);
	return fits(&own->work, allowed);
}

/* This one wakes it, or has been interrupted by whoever does. */
static bool lets_go(const struct task_struct *waker)
{
	u64 ran = used_by(waker), allowed = READ_ONCE(go) * (u64)NSEC_PER_USEC;
	struct lately *own = lately_of(waker, ran);
	unsigned long times = waker->nvcsw - own->slept;

	if (times) {	/* The go in which it woke somebody the last time has ended at the latest where this one began */
		took(&own->rest, (waker->se.prev_sum_exec_runtime - own->ran) / times, allowed);
		own->ran = ran;
		own->slept = waker->nvcsw;
	}
	return ran - own->ran <= allowed && fits(&own->rest, allowed);
}

/* When this CPU has come out of the idle loop, in ticks of the counter */
static DEFINE_PER_CPU(u64, awake);

/* Whether this CPU will soon be free for the woken task. Every wake-up counts for the guesses, so this comes first. */
static bool soon_free(void)
{
	/* An interrupt has woken the CPU as well. What it brings may take long: nobody can run here while frames keep coming. */
	if (is_idle_task(current))
		return !too_long(__this_cpu_read(awake), READ_ONCE(go));
	/* A shell that waits for one program after another stays where its memory is warm. */
	return lets_go(current) && !(current->flags & PF_EXITING);
}

static bool has_time(const struct task_struct *task, int here, int there)
{
	const struct rq *rq = rq_of(task_cfs_rq(current));	/* modules may not ask for this_rq() */
	unsigned long busy = READ_ONCE(rq->cfs.avg.util_avg);
	u64 most = READ_ONCE(locks) * (u64)NSEC_PER_USEC;

	if (task_cpu(task) != here)
		busy += READ_ONCE(task->se.avg.util_avg);
	if (there == ASLEEP && READ_ONCE(rq->nr_running) <= 4 && busy < READ_ONCE(calm))
		return true;
	return same_lock(task) && single_task_running() && current->se.sum_exec_runtime <= most * (current->nvcsw + 1) &&
	       used_by(current) - current->se.prev_sum_exec_runtime <= most;
}

/*
 * A task that writes to a pipe or a socket is usually about to wait for the reply and says so with WF_SYNC.
 * The scheduler still sends the reader to a free CPU, which is cheap to wake on real hardware. Here that CPU
 * sleeps in WFI, and by the time the host has brought it back, the reader could have finished on this one.
 * A writer that keeps computing, like gzip in a pipeline, does not count. Neither does a network interrupt:
 * it says WF_SYNC too, on top of a task that has nothing to do with it.
 *
 * A CPU that looks out takes a call within a microsecond, and two CPUs have two caches. So only those who do nothing but talk
 * to each other are quicker on one: a database and its client are not.
 */
static int pick_cpu(struct task_struct *task, int last, int flags)
{
	int cpu = select_cpu(task, last, flags), here = smp_processor_id(), there = atomic_read(per_cpu_ptr(&state, cpu));
	const struct pt_regs *regs = task_pt_regs(current);
	bool futex = !(flags & WF_SYNC);
	/* Every wake-up counts for the guesses, whether they are needed this time or not. */
	bool both_brief = (flags & WF_TTWU) && is_brief(task) & soon_free();
	bool answer = !in_hardirq() && !(current->flags & PF_KTHREAD) && in_syscall(regs) && (!futex || wakes_one_by_futex(regs)) &&
		      soon_asleep(current, task, futex);

	if (cpu == here || there == AWAKE || !cpumask_test_cpu(here, task->cpus_ptr))
		return cpu;
	if (answer && (there == ASLEEP || (there == LOOKING && only_talks(current, futex) && only_talks(task, futex))) &&
	    READ_ONCE(current->se.avg.util_avg) < READ_ONCE(stay) && single_task_running())
		return here;
	return both_brief && has_time(task, here, there) ? here : cpu;
}

/* The scheduler's table is read-only, so write through a second mapping of its page. */
static bool __init replace(const void *entry, const char *expected, void *with)
{
	struct page *page = phys_to_page(__pa_symbol(entry));
	char name[KSYM_SYMBOL_LEN];
	void *map;

	sprint_symbol_no_offset(name, *(const unsigned long *)entry);
	map = strcmp(name, expected) ? NULL : vmap(&page, 1, VM_MAP, PAGE_KERNEL);
	if (!map) {
		pr_warn("geckon_idle: %s stays as it is\n", name);
		return false;
	}
	smp_store_release((void **)(map + offset_in_page(entry)), with);
	vunmap(map);
	return true;
}

static void __init take_choice(void)
{
	const struct sched_class *fair = current->sched_class;

	select_cpu = fair->select_task_rq;
	yield_cpu = fair->yield_task;
	if (replace(&fair->select_task_rq, "select_task_rq_fair", pick_cpu))
		replace(&fair->yield_task, "yield_task_fair", give_cpu);
}

/* ---- idle loop ---- */
static struct geckon_card *card;

void geckon_watch(struct geckon_card *new)
{
	smp_store_release(&card, new);
	/* The idle loop looks at the card while RCU watches it. */
	if (!new)
		synchronize_rcu();
}
EXPORT_SYMBOL_GPL(geckon_watch);

static __always_inline bool wanted(void)
{
	return need_resched() || read_sysreg(isr_el1);
}

/* From here on only an interrupt can wake us, so look for a call one last time. */
static void look_away(atomic_t *mine, int next)
{
	if (atomic_xchg(mine, next) == CALLED) {
		isb();	/* Like an interrupt, forget instructions fetched before: the kernel may have patched them */
		set_thread_flag(TIF_NEED_RESCHED);
	}
}

/*
 * Stands still until somebody writes to *mine, until an interrupt comes, or for about a microsecond: that often the host's
 * timer lets every core go on. A loop with cpu_relax() runs at full speed instead and takes several times more power.
 *
 * The order matters: forget the old events, have the processor watch *mine, look once more. Whatever comes after this look
 * is an event and ends the wait. An interrupt gets here through the hypervisor, and its return to the guest is an event
 * as well. Should one get lost all the same, the next look is a microsecond away.
 */
static void stand_still(atomic_t *mine)
{
	u64 is, irq;

	asm volatile(
	"	sevl\n"
	"	wfe\n"
	"	ldxr	%w[is], %[mine]\n"
	"	eor	%w[is], %w[is], %w[looking]\n"
	"	mrs	%[irq], isr_el1\n"
	"	orr	%[irq], %[irq], %[is]\n"
	"	cbnz	%[irq], 1f\n"
	"	wfe\n"
	"1:"
	: [is] "=&r" (is), [irq] "=&r" (irq), [mine] "+Q" (mine->counter)
	: [looking] "r" (LOOKING)
	: "memory");
}

/*
 * A hypervisor may take WFE for WFI and put this CPU to sleep until the next interrupt, but the others have been told not to
 * send any. A single long wait means that the host has run something else on this core, several in a row mean that it does
 * just that. Then nobody stands still any more.
 */
static DEFINE_PER_CPU(unsigned int, late);
static void wait_a_little(atomic_t *mine)
{
	u64 begin;

	if (!READ_ONCE(doze)) {
		cpu_relax();
		return;
	}
	begin = __arch_counter_get_cntvct();
	stand_still(mine);
	if (!too_long(begin, 200)) {
		__this_cpu_write(late, 0);
	} else if (__this_cpu_inc_return(late) == 4) {
		WRITE_ONCE(doze, false);
		pr_warn("geckon_idle: the host takes too long to end a wait, looking out at full speed\n");
	}
}

/* The host has to end a wait soon even if nothing happens: only the loop above sees that the card has something. */
static void __init try_standing(void)
{
	static atomic_t nobody __initdata = ATOMIC_INIT(LOOKING);
	int i, slow = 0;

	for (i = 0; i < 5; i++) {
		u64 begin = __arch_counter_get_cntvct();

		stand_still(&nobody);
		slow += too_long(begin, 10);
	}
	if (slow > 2) {
		doze = false;
		pr_info("geckon_idle: a wait lasts too long on this host, looking out at full speed\n");
	}
}

/* Waits for something to do without sleeping. Returns false if nothing has come. */
static bool look_out(atomic_t *mine, u64 begin, u64 watch)
{
	struct geckon_card *own = smp_load_acquire(&card);
	bool frames = false, found = true;
	u64 now = begin;

	if (own && !own->start(own))
		own = NULL;
	atomic_set(mine, LOOKING);
	while (!wanted() && atomic_read(mine) == LOOKING) {
		if (own && own->ready(own)) {
			frames = true;
			break;
		}
		now = __arch_counter_get_cntvct();
		if (now - begin >= watch) {
			found = false;
			break;
		}
		wait_a_little(mine);
	}
	look_away(mine, found ? AWAKE : ASLEEP);
	__this_cpu_write(awake, now);
	if (frames) {
		/* The softirq runs right here, so whoever waits for the frames is on this CPU. */
		local_bh_disable();
		own->stop(own, true);
		local_irq_enable();
		local_bh_enable();
		local_irq_disable();
	} else if (own) {
		own->stop(own, false);
	}
	return found;
}

static int __cpuidle geckon_idle(struct cpuidle_device *dev, struct cpuidle_driver *drv, int index)
{
	u32 *window = this_cpu_ptr(&outlook.window);
	s32 *saved = this_cpu_ptr(&outlook.saved);
	atomic_t *mine = this_cpu_ptr(&state);
	u64 begin = __arch_counter_get_cntvct();
	u64 most = ticks(READ_ONCE(limit)), pay = ticks(READ_ONCE(pays));
	u64 watch = min_t(u64, *window, most), spent;

	if (watch && *saved >= (s32)watch) {
		if (look_out(mine, begin, watch)) {
			*saved = min_t(s64, *saved + pay, 3 * most);
			return index;
		}
		*saved -= watch;
	}
	atomic_set(mine, ASLEEP);
	if (!wanted()) {
		ct_cpuidle_enter();
		dsb(sy);
		wfi();
		ct_cpuidle_exit();
	}
	atomic_set(mine, AWAKE);
	__this_cpu_write(awake, __arch_counter_get_cntvct());
	spent = __this_cpu_read(awake) - begin;
	if (spent > most) {
		*window = 0;
	} else {
		*saved = min_t(s64, *saved + pay, 3 * most);
		if (spent > watch)
			*window = clamp_t(u64, watch * 2, most / 8, most);
	}
	return index;
}

/*
 * Both states are the same. But with just one, the kernel doesn't ask the governor whether to stop
 * the tick and leaves it on, so that every sleep starts with a needless wakeup by the next tick.
 */
static struct cpuidle_driver driver = {
	.name = "geckon",
	.owner = THIS_MODULE,
	.states[0] = {
		.enter = geckon_idle,
		.exit_latency = 1,
		.target_residency = 1,
		.name = "WFI",
		.desc = "watch, then WFI",
		.flags = CPUIDLE_FLAG_RCU_IDLE,
	},
	.states[1] = {
		.enter = geckon_idle,
		.exit_latency = 1,
		.target_residency = TICK_USEC,
		.name = "WFI long",
		.desc = "longer than a tick",
		.flags = CPUIDLE_FLAG_RCU_IDLE,
	},
	.state_count = 2,
};

/* There is no way back: every CPU's idle device holds on to the module. */
static int __init geckon_idle_init(void)
{
	int error;

	/* used_by() takes one clock for the other. */
	BUILD_BUG_ON(IS_ENABLED(CONFIG_IRQ_TIME_ACCOUNTING) || IS_ENABLED(CONFIG_PARAVIRT_TIME_ACCOUNTING));
	try_standing();
	error = cpuidle_register(&driver, NULL);
	if (!error) {
		take_calls();
		take_choice();
	}
	return error;
}
module_init(geckon_idle_init);

MODULE_DESCRIPTION("Idle loop for virtual CPUs");
MODULE_LICENSE("GPL");
