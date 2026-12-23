/*
 * telecan.h - a telecan server for microcontrollers. API DRAFT, NOT IMPLEMENTED.
 *
 * Makes a device with a CAN controller and a network show up in tuican and
 * pelican like an adapter plugged into the computer. What goes over the wire is
 * in ../PROTOCOL.md.
 *
 * How it is meant to fit into a firmware (an ESP32 with TWAI, an STM32 with a
 * modem, ...):
 *
 *   - No heap, no threads, no globals. All state is in a telecan_t the
 *     application provides, and buffers are arrays of fixed size inside it.
 *   - The library never touches hardware. The application hands it three small
 *     tables of functions: network, CAN and system.
 *   - telecan_poll() does all the work and never blocks. Call it from one task
 *     or a main loop, at least as often as the shortest period to be sent.
 *   - One client at a time. A second one is turned away.
 *
 *     static telecan_t tc;
 *
 *     void app_main(void) {
 *         telecan_config_t cfg = TELECAN_CONFIG_DEFAULT;
 *         cfg.key  = key;              // 32 random bytes made once, kept in NVS
 *         cfg.name = "engine bay";
 *         cfg.net  = &my_net;
 *         cfg.can  = &my_can;
 *         cfg.sys  = &my_sys;
 *         telecan_init(&tc, &cfg);
 *         for (;;) {
 *             uint32_t us = telecan_poll(&tc);
 *             wait_for_can_or_network_or(us);
 *         }
 *     }
 */
#ifndef TELECAN_H
#define TELECAN_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define TELECAN_PROTOCOL_VERSION 1
#define TELECAN_PORT             4226
#define TELECAN_KEY_LEN          32

/* ---- sizes, override before including or on the command line ------------- */

/* Longest plaintext accepted from the client. The protocol's minimum is 320. */
#ifndef TELECAN_RX_MESSAGE
#define TELECAN_RX_MESSAGE 512
#endif

/* Longest plaintext sent; received frames are gathered up to this size. No more
 * than 1024, which is the least every client accepts. */
#ifndef TELECAN_TX_MESSAGE
#define TELECAN_TX_MESSAGE 1024
#endif

/* Periodic sends held at once; the client is told. */
#ifndef TELECAN_MAX_CYCLIC
#define TELECAN_MAX_CYCLIC 32
#endif

/* 8, or 64 for a CAN FD controller. */
#ifndef TELECAN_MAX_DATA
#define TELECAN_MAX_DATA 8
#endif

/* Bytes set aside for the Noise state; to be settled by the implementation. */
#ifndef TELECAN_NOISE_STATE
#define TELECAN_NOISE_STATE 512
#endif

/* ---- types --------------------------------------------------------------- */

typedef enum {
    TELECAN_OK = 0,
    TELECAN_ERR_CONFIG  = -1, /* a required field or function is missing */
    TELECAN_ERR_BITRATE = -2, /* the controller cannot do this bit rate */
    TELECAN_ERR_BUSY    = -3, /* transmit queue full; counted as a tx error */
    TELECAN_ERR_BUS_OFF = -4, /* the controller left the bus */
    TELECAN_ERR_IO      = -5  /* anything else */
} telecan_err_t;

typedef struct {
    uint32_t id;      /* 11 or 29 bits, without any flag */
    bool     extended;
    bool     fd;
    bool     brs;
    uint8_t  len;     /* bytes, not a DLC code */
    uint8_t  data[TELECAN_MAX_DATA];
} telecan_frame_t;

/* ---- what the application provides ----------------------------------------
 * `ctx` is the pointer stored next to the functions, passed back untouched.
 * None of these may block. */

/* A listening TCP socket with room for one connection. */
typedef struct {
    void *ctx;
    /* A client waiting? Accept it and return true. */
    bool (*accept)(void *ctx);
    /* Bytes moved, 0 if it would block, negative if the connection is gone. */
    int  (*recv)(void *ctx, uint8_t *buf, size_t len);
    int  (*send)(void *ctx, const uint8_t *buf, size_t len);
    /* Close the client connection, not the listening socket. */
    void (*close)(void *ctx);
} telecan_net_t;

typedef struct {
    void *ctx;
    /* Go on the bus. `data_bitrate` is 0 for classic CAN. */
    telecan_err_t (*open)(void *ctx, uint32_t bitrate, uint32_t data_bitrate);
    /* Go off it. Called whenever the client is gone. */
    void (*close)(void *ctx);
    /* Queue one frame. */
    telecan_err_t (*send)(void *ctx, const telecan_frame_t *frame);
    /* Fetch one received frame and the telecan_sys_t.now_us() time it arrived,
     * ideally taken in the interrupt. False when there is none. */
    bool (*recv)(void *ctx, telecan_frame_t *frame, uint64_t *at_us);
} telecan_can_t;

typedef struct {
    void *ctx;
    /* Microseconds since any fixed moment; must not wrap or go back. */
    uint64_t (*now_us)(void *ctx);
    /* Cryptographic randomness (esp_fill_random with the radio on, an RNG
     * peripheral). A predictable source here undoes the encryption. */
    void (*random)(void *ctx, uint8_t *buf, size_t len);
    /* Optional: one line of text about what is happening. */
    void (*log)(void *ctx, const char *text);
} telecan_sys_t;

typedef struct {
    /* TELECAN_KEY_LEN secret bytes, different on every device. Clients type
     * them in as hex: telecan://<hex>@<host>. Copied by telecan_init(). */
    const uint8_t *key;
    const char *name;            /* what clients see the device called */
    const char *interface_id;    /* must not change between boots */
    const char *interface_label; /* for people */
    bool fixed_bitrate;          /* do not let the client choose one */
    bool can_fd;                 /* offer CAN FD data rates */
    const telecan_net_t *net;    /* these three must outlive the telecan_t */
    const telecan_can_t *can;
    const telecan_sys_t *sys;
} telecan_config_t;

#define TELECAN_CONFIG_DEFAULT                                                 \
    { NULL, "telecan", "can0", "CAN", false, false, NULL, NULL, NULL }

/* ---- state ----------------------------------------------------------------
 * Public only so that it can be allocated statically. Do not touch. */

typedef struct {
    bool     used;
    uint16_t slot;
    uint32_t period_us;
    uint64_t next_us;
    uint64_t count;
    telecan_frame_t frame;
} telecan_cyclic_t;

typedef struct {
    telecan_config_t cfg;
    uint8_t  key[TELECAN_KEY_LEN];
    uint8_t  state;              /* idle, handshake, hello, ready, open */
    bool     trace;
    uint64_t heard_us;           /* for the 5 s silence limit */
    uint64_t said_us;            /* for the 1 s ping */
    uint64_t stats_us;
    uint64_t tx, tx_errors, rx;
    uint32_t dropped;            /* frames the network had no room for */
    uint16_t client_max_message;
    uint64_t nonce_in, nonce_out;
    union {                      /* aligned storage for the Noise state */
        uint64_t align;
        uint8_t  bytes[TELECAN_NOISE_STATE];
    } noise;
    size_t   in_len, out_len, out_sent;
    uint8_t  in[2 + TELECAN_RX_MESSAGE + 16];
    uint8_t  out[2 + TELECAN_TX_MESSAGE + 16];
    telecan_cyclic_t cyclic[TELECAN_MAX_CYCLIC];
} telecan_t;

/* ---- functions ------------------------------------------------------------ */

/* Set up. Checks the configuration; touches neither the network nor the bus. */
telecan_err_t telecan_init(telecan_t *tc, const telecan_config_t *cfg);

/* Do whatever is due: accept, handshake, read requests, send periodic frames,
 * forward received ones, ping, notice a dead client. When the client goes, all
 * periodic sends stop and can->close() is called before this returns.
 *
 * Returns how many microseconds may pass before the next call, if neither the
 * network nor the CAN controller has anything new before then. */
uint32_t telecan_poll(telecan_t *tc);

/* Tell the client the controller left the bus, and later that it is back, after
 * the application dealt with it (bus-off recovery). Periodic sends are kept and
 * held in between. */
void telecan_bus_lost(telecan_t *tc);
void telecan_bus_back(telecan_t *tc);

/* Show the user a line of text, as an adapter error would. */
void telecan_report(telecan_t *tc, const char *text);

/* A client has the interface open. For an LED. */
bool telecan_active(const telecan_t *tc);

/* Hang up and go off the bus, e.g. before a firmware update. The next poll
 * accepts clients again. */
void telecan_disconnect(telecan_t *tc);

/* The address to show the user, telecan://<hex>@<host>, for a display or a
 * serial console. Returns the length needed; writes at most `len` bytes,
 * always terminated. */
size_t telecan_address(const telecan_t *tc, const char *host, char *buf, size_t len);

#ifdef __cplusplus
}
#endif

#endif /* TELECAN_H */
