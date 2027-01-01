// ESP-IDF 5.5.7 / ESP32-S3. One owner before any driver, VFS reader
// or logging task. No ISR, software queue, retries, or protocol state here.
#include "driver/uart.h"
#include "esp_attr.h"
#include "hal/uart_ll.h"
#include "soc/uart_pins.h"
#include "sdkconfig.h"

_Static_assert(SOC_UART_FIFO_LEN == 128, "unexpected UART FIFO size");
_Static_assert(U0TXD_GPIO_NUM == 43 && U0RXD_GPIO_NUM == 44, "unexpected UART0 pins");
#define PORT UART_NUM_0
#define HW UART_LL_GET_HW(PORT)
#define RX_FAULTS (UART_INTR_PARITY_ERR | UART_INTR_FRAM_ERR | UART_INTR_RXFIFO_OVF | \
                   UART_INTR_BRK_DET | UART_INTR_GLITCH_DET | UART_INTR_RS485_CLASH)

int f1_uart_init(void) {
#if !CONFIG_ESP_CONSOLE_NONE || !CONFIG_ESP_CONSOLE_SECONDARY_NONE
    return 0;
#else
    const uart_config_t cfg = {
        .baud_rate = 115200,
        .data_bits = UART_DATA_8_BITS,
        .parity = UART_PARITY_DISABLE,
        .stop_bits = UART_STOP_BITS_1,
        .flow_ctrl = UART_HW_FLOWCTRL_DISABLE,
        .source_clk = UART_SCLK_DEFAULT,
    };
    if (uart_is_driver_installed(PORT) || uart_param_config(PORT, &cfg) != ESP_OK ||
        uart_set_pin(PORT, U0TXD_GPIO_NUM, U0RXD_GPIO_NUM,
                     UART_PIN_NO_CHANGE, UART_PIN_NO_CHANGE) != ESP_OK) {
        return 0;
    }
    uart_ll_disable_intr_mask(HW, UART_LL_INTR_MASK);
    return !uart_is_driver_installed(PORT) && uart_ll_is_tx_idle(HW);
#endif
}

// Only before opening RX. Never clear latched errors during an exchange.
int f1_uart_clear(void) {
    uart_ll_rxfifo_rst(HW);
    uart_ll_clr_intsts_mask(HW, UART_LL_INTR_MASK);
    return uart_ll_get_rxfifo_len(HW) == 0 && !(uart_ll_get_intraw_mask(HW) & RX_FAULTS);
}

int IRAM_ATTR f1_uart_read(void) {
    if (uart_ll_get_intraw_mask(HW) & RX_FAULTS) return -1;
    int result = -2;
    if (uart_ll_get_rxfifo_len(HW)) {
        uint8_t byte;
        uart_ll_read_rxfifo(HW, &byte, 1);
        result = byte;
    }
    return (uart_ll_get_intraw_mask(HW) & RX_FAULTS) ? -1 : result;
}

int IRAM_ATTR f1_uart_write(uint8_t byte) {
    if (uart_ll_get_intraw_mask(HW) & RX_FAULTS) return -1;
    if (!uart_ll_get_txfifo_len(HW)) return 0;
    uart_ll_write_txfifo(HW, &byte, 1);
    return 1;
}

int IRAM_ATTR f1_uart_idle(void) {
    return uart_ll_is_tx_idle(HW);
}

// Low-level ESP32-S3 ROM miniz only. Each call emits one byte-aligned
// FULL_FLUSH block (or FINISH), with no state/pointers retained across polls.
#define MINIZ_NO_ZLIB_COMPATIBLE_NAMES
#include "miniz.h"
_Static_assert(sizeof(tdefl_compressor) <= 192*1024, "ROM deflate scratch");
_Static_assert(_Alignof(tdefl_compressor) <= 4, "ROM deflate alignment");
size_t f1_deflate_block(void *scratch, size_t space, const unsigned char *src,
                        size_t n, unsigned char *dst, size_t cap, int final, uint32_t *crc) {
    if (space < sizeof(tdefl_compressor) || ((uintptr_t)scratch % _Alignof(tdefl_compressor))
        || !n || n > 4096 || cap < 8192) return 0;
    tdefl_compressor *d = scratch;
    if (tdefl_init(d, NULL, NULL, TDEFL_GREEDY_PARSING_FLAG |
                   TDEFL_FORCE_ALL_STATIC_BLOCKS | 1) != TDEFL_STATUS_OKAY) return 0;
    size_t in = n, out = cap;
    tdefl_status status = tdefl_compress(d, src, &in, dst, &out,
                                        final ? TDEFL_FINISH : TDEFL_FULL_FLUSH);
    if (status != (final ? TDEFL_STATUS_DONE : TDEFL_STATUS_OKAY) ||
        in != n || !out || out >= cap) return 0;
    *crc = mz_crc32(*crc, src, n);
    return out;
}
