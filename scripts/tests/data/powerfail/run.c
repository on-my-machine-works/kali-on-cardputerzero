/* SPDX-License-Identifier: GPL-2.0 */
/* Runs the driver with the fake kernel: run NAME=VALUE... Prints one line for each event. */
#include "fake_kernel.h"
#include "powerfail_suo.c"

static struct platform_device pdev;

static void show(void)
{
	char text[4096] = "";
	int before = chip_reads, writes = chip_writes;
	ssize_t len = dev_attr_m5ioe1_status.show(&pdev.dev, &dev_attr_m5ioe1_status, text);

	event("status %zd, %d reads, %d writes", len < 0 ? len : 0, chip_reads - before, chip_writes - writes);
	fputs(text, stdout);
}

int main(int argc, char **argv)
{
	s64 run_for = 20000, unload_at = -1, halt_at = -1, show_at[4] = { -1, -1, -1, -1 };
	static const u8 power[16] = { 1, 1, 0xD0, 7, 0xE8, 3, POWER_ON, 0, 6, 0x13, 1, 0x34, 8, 0, 2, 3 };
	int shows = 0;

	chip[0] = 0x34;
	chip[1] = 0x12;
	chip[2] = 0x5A;
	memcpy(chip + 0xB0, power, sizeof(power));
	now = 100000;
	for (int i = 1; i < argc; i++) {
		char *value = strchr(argv[i], '=');
		long n;

		if (!value)
			return 2;
		*value++ = 0;
		n = strtol(value, NULL, 0);
		if (!strcmp(argv[i], "uptime"))
			now = n;
		else if (!strcmp(argv[i], "move"))
			switch_moves[next_move++] = now + n;
		else if (!strcmp(argv[i], "vault"))
			vault_open = true, vault_takes = n;
		else if (!strcmp(argv[i], "run"))
			run_for = n;
		else if (!strcmp(argv[i], "unload"))
			unload_at = n;
		else if (!strcmp(argv[i], "halt"))
			halt_at = n;
		else if (!strcmp(argv[i], "show"))
			show_at[shows++] = n;
		else if (!strcmp(argv[i], "rev"))
			chip[2] = n;
		else if (!strcmp(argv[i], "state"))
			chip[0xB6] = n, chip[0xB0] = 0, hold_from_entry = 3000, state_since = now;
		else if (!strcmp(argv[i], "honour"))
			chip_honours_change = n;
		else if (!strcmp(argv[i], "skew"))
			chip_skew = n;
		else if (!strcmp(argv[i], "deaf"))
			irq_deaf = n;
		else if (!strcmp(argv[i], "sync"))
			sync_takes = n;
		else if (!strcmp(argv[i], "syncerror"))
			sync_fails = value;
		else if (!strcmp(argv[i], "flusherror"))
			flush_error = n;
		else if (!strcmp(argv[i], "remount"))
			remount_takes = n;
		else if (!strcmp(argv[i], "writable"))
			never_readonly = value;
		else if (!strcmp(argv[i], "powered"))
			rail_has_other_power = n;
		else if (!strcmp(argv[i], "error"))
			bus_error = -EIO, bus_error_reg = n;
		else
			return 2;
	}
	next_move = 0;

	if (setjmp(the_end))
		return 0;
	if (the_driver->probe(&pdev))
		end("probe failed");
	event("ready");
	for (s64 t = 0; t < run_for; t++) {
		for (int i = 0; i < shows; i++)
			if (show_at[i] == t)
				show();
		if (t == halt_at)
			kernel_power_off();
		if (t == unload_at) {
			while (step_count)
				step_count--, steps[step_count].action(steps[step_count].data);
			event("unloaded");
		}
		advance(1);
	}
	event("end: READY=%d hold=%u irq %s", chip[0xB0], chip_hold(),
	      !irq_handler ? "free" : irq_depth ? "off" : "on");
	return 0;
}
