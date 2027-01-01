/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef GECKON_IDLE_H
#define GECKON_IDLE_H

#include <linux/types.h>

/*
 * A device that an idle CPU can look at itself instead of waiting for an interrupt. All of them
 * are called by the idle task with interrupts off, ready() and stop() only after start() has
 * returned true.
 */
struct geckon_card {
	bool (*start)(struct geckon_card *card);
	bool (*ready)(struct geckon_card *card);
	/* May raise a softirq. */
	void (*stop)(struct geckon_card *card, bool ready);
};

/* There can be one, NULL takes it away. */
void geckon_watch(struct geckon_card *card);

#endif
