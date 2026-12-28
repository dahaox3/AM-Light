#pragma once

#include <guiddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct AmlAsio AmlAsio;

/* Interleaved stereo Q31, left aligned. First call Prepare(capacity), then
   Fill if Prepare returned S_OK. Return S_OK for a full period or an explicit
   tail, S_FALSE for sealed empty EOS, 0x88770001 for a temporary wait, or a
   failing HRESULT. No allocation, blocking or exceptions on this thread. */
typedef int32_t (*AmlAsioRead)(void *ctx, int32_t *pcm, uint32_t capacity,
                              uint32_t *written, uint32_t *end);

typedef struct AmlAsioFormat {
    uint32_t sample_rate, valid_bits, container_bits, is_float;
    uint32_t period_frames, output_latency_frames;
} AmlAsioFormat;

enum {
    AML_ASIO_CLOSED = 0, AML_ASIO_OPEN = 1,
    AML_ASIO_RUNNING = 2, AML_ASIO_FAULTED = 3
};

typedef struct AmlAsioStats {
    uint64_t submitted_frames, submitted_buffers, silence_frames;
    uint64_t source_waits, client_starts, underruns, drain_ms;
    uint32_t state, waiting, eos, complete, reopen;
    uint32_t period_frames, output_latency_frames;
    int32_t last_error;
    /* Native driver results. INT32_MIN means that operation was skipped. */
    int32_t stop_result, dispose_result;
    /* Reuses a reserved word. True only after media resumed and every
       silent frame in this running endpoint was a zero-read source wait. */
    uint32_t remaining_refs, wait_recovered;
    /* QPC ticks at submission of submitted_frames. Zero if unavailable. */
    uint64_t submitted_qpc;
} AmlAsioStats;

/* Serialize control calls. stats and set_blocked can run concurrently with
   control calls. Keep the handle alive until all observers are gone. */
AmlAsio *aml_asio_create(void);
void aml_asio_destroy(AmlAsio *sink);
/* Caller validates the CLSID against registered 64-bit ASIO drivers.
   Only stereo output pair 0/1. A successful open writes the endpoint format.
   If conversion is allowed the caller supplies a source in this format. */
int32_t aml_asio_open(AmlAsio *sink, const GUID *driver_clsid,
                      uint32_t sample_rate, uint32_t source_bits,
                      uint32_t allow_conversion, AmlAsioFormat *format);
int32_t aml_asio_start(AmlAsio *sink, void *ctx, AmlAsioRead read);
void aml_asio_set_blocked(AmlAsio *sink, uint32_t blocked);
void aml_asio_stats(const AmlAsio *sink, AmlAsioStats *stats);
/* stop retains the driver. close releases it. A nonzero drain stops reading
   the source and waits for previously submitted periods before stopping.
   Both wait for in-flight callbacks before returning ownership of ctx. */
int32_t aml_asio_stop(AmlAsio *sink, uint32_t drain);
int32_t aml_asio_close(AmlAsio *sink, uint32_t drain);

#ifdef __cplusplus
}
static_assert(sizeof(AmlAsioFormat) == 24);
static_assert(sizeof(AmlAsioStats) == 112);
#endif
