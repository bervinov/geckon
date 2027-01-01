/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Requests to /proc/geckon-x86, see geckon_x86.c */
#ifndef GECKON_X86_H
#define GECKON_X86_H

#include <linux/ioctl.h>
#include <linux/types.h>

/* Tells the present contents of a file from its other contents and from all other files, but only until the next start of Linux. */
struct x86_contents {
	__u64 inode, changes, size, seconds;
	__u32 nanoseconds, generation;
};

struct x86_lesson {
	__u64 places;		/* LEARN: addresses of guest code, __u64 each. NEXT: offsets in the file, __u32 each */
	__u32 count;		/* NEXT: room for them, then how many there are */
	__s32 program;		/* NEXT, SAME: descriptor of the file */
	struct x86_contents contents;	/* NEXT, SAME, KNOW: what the file had in it */
	char ready[72];		/* KNOW: name of the file with ready code for these contents */
};

/* For everybody */
#define X86_OPEN  _IO('x', 1)	/* the argument is an address of guest code; returns a descriptor of ready code */
#define X86_LEARN _IOW('x', 2, struct x86_lesson)	/* this code had to be translated */
#define X86_SPARE _IO('x', 3)	/* returns a descriptor of another translator */
#define X86_ORDER _IO('x', 4)	/* does the processor keep the order of Intel for this process? */
/* For the service that makes ready code */
#define X86_NEXT  _IOWR('x', 5, struct x86_lesson)	/* waits for a lesson. One without places asks if there is ready code already */
#define X86_SAME  _IOW('x', 6, struct x86_lesson)	/* does the file still have the same contents? */
#define X86_KNOW  _IOW('x', 7, struct x86_lesson)	/* this is the ready code for the contents */

#endif
