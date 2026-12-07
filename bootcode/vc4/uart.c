/*
 * HATOS open bootcode — PL011 UART0 on GPIO 14/15 at 115200 8N1.
 *
 * With the UART clock at 3 MHz (clock.c), 3 MHz / (16 * 115200) = 1.627, so
 * IBRD = 1 and FBRD = 40 (0.627 * 64).
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

#include "vc4.h"

#define UART_FR_TXFF (1u << 5)

static void gpio_uart0(void) {
	/* GPIO 14/15 to ALT0 (TXD0/RXD0). */
	uint32_t fsel = VC4_MMIO(GPFSEL1);
	fsel &= ~((7u << 12) | (7u << 15));
	fsel |= (4u << 12) | (4u << 15);
	VC4_MMIO(GPFSEL1) = fsel;
}

void uart_init(void) {
	gpio_uart0();
	VC4_MMIO(UART0_CR) = 0;
	VC4_MMIO(UART0_ICR) = 0x7ff;
	VC4_MMIO(UART0_IBRD) = 1;
	VC4_MMIO(UART0_FBRD) = 40;
	VC4_MMIO(UART0_LCRH) = 0x70; /* 8 bits, FIFO on */
	VC4_MMIO(UART0_CR) = 0x301;  /* UART, TX and RX enable */
}

void uart_putc(char c) {
	while ((VC4_MMIO(UART0_FR) & UART_FR_TXFF) != 0) {
		/* wait while the transmit FIFO is full */
	}
	VC4_MMIO(UART0_DR) = (uint32_t)(unsigned char)c;
}

void uart_puts(const char *s) {
	while (*s != '\0') {
		if (*s == '\n') {
			uart_putc('\r');
		}
		uart_putc(*s++);
	}
}

void uart_put_u32(uint32_t value) {
	char buf[10];
	int n = 0;
	if (value == 0) {
		uart_putc('0');
		return;
	}
	while (value != 0) {
		buf[n++] = (char)('0' + (value % 10));
		value /= 10;
	}
	while (n > 0) {
		uart_putc(buf[--n]);
	}
}

void uart_put_hex32(uint32_t value) {
	static const char digits[] = "0123456789abcdef";
	uart_puts("0x");
	for (int shift = 28; shift >= 0; shift -= 4) {
		uart_putc(digits[(value >> shift) & 0xfu]);
	}
}
