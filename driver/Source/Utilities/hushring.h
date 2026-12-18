/*++

Copyright (c) Hushwave. Portions derived from the Microsoft Simple Audio
Sample (MS-PL).

Module Name:

    hushring.h

Abstract:

    Shared-memory ring buffer between the Hushwave engine (user mode,
    producer) and this driver (consumer), and the per-stream source that
    turns ring samples into the capture stream's format.

    The layout MUST match engine/src/ring.rs (RingHeader):

      offset   0  ULONG  Magic        "HWRB" = 0x42525748
      offset   4  ULONG  Version      1
      offset   8  ULONG  Capacity     samples, power of two
      offset  12  ULONG  SampleRate   48000
      offset  64  LONG64 WritePos     owned by the engine
      offset 128  LONG64 ReadPos      owned by the driver
      offset 136  LONG64 Underruns    owned by the driver
      offset 144  LONG64 Trims        owned by the driver
      offset 152  LONG   Active       1 while a capture stream is open
      offset 192  float  Data[Capacity]

    The section is created by the driver as
    \BaseNamedObjects\HushwaveMicRing ("Global\HushwaveMicRing" from user
    mode) so that an unprivileged engine process can open it.

--*/

#ifndef _HUSHWAVE_HUSHRING_H_
#define _HUSHWAVE_HUSHRING_H_

#define HUSH_RING_MAGIC         0x42525748UL
#define HUSH_RING_VERSION       1UL
#define HUSH_RING_CAPACITY      16384UL                 // samples (~341 ms)
#define HUSH_RING_SAMPLE_RATE   48000UL
#define HUSH_RING_HEADER_BYTES  192UL
#define HUSH_RING_BYTES         (HUSH_RING_HEADER_BYTES + HUSH_RING_CAPACITY * 4UL)

// Jitter buffer policy (samples at 48 kHz). The engine delivers 480-sample
// frames every 10 ms; we start (and restart after an underrun) once one frame
// plus a 5 ms margin is queued, and drop back to that level if more than
// 30 ms piles up (clock drift between the microphone and this endpoint).
#define HUSH_RING_PRIME_SAMPLES 720UL
#define HUSH_RING_TRIM_SAMPLES  1440UL

typedef struct _HUSH_RING_HEADER
{
    ULONG           Magic;
    ULONG           Version;
    ULONG           Capacity;
    ULONG           SampleRate;
    UCHAR           Pad0[48];
    volatile LONG64 WritePos;
    UCHAR           Pad1[56];
    volatile LONG64 ReadPos;
    volatile LONG64 Underruns;
    volatile LONG64 Trims;
    volatile LONG   Active;
    UCHAR           Pad2[36];
} HUSH_RING_HEADER, *PHUSH_RING_HEADER;

C_ASSERT(sizeof(HUSH_RING_HEADER) == HUSH_RING_HEADER_BYTES);

//
// Global ring lifetime (PASSIVE_LEVEL). Initialization failure is not fatal:
// the endpoint then delivers silence.
//
NTSTATUS HushRingInitialize();
VOID     HushRingShutdown();

//
// Per-stream converter: ring samples -> stream format. Supports 1 or 2
// channels (mono is duplicated), 16-bit PCM, 32-bit PCM and 32-bit float.
// Generate() runs at <= DISPATCH_LEVEL and never touches pageable memory.
//
class HushRingSource
{
public:
    HushRingSource();

    NTSTATUS Init(_In_ ULONG Channels, _In_ ULONG BitsPerSample, _In_ BOOLEAN IsFloat);

    // Mark the stream as open (Active=1) and discard stale ring data.
    VOID Open();

    // Mark the stream as closed (Active=0).
    VOID Close();

    VOID Generate(_Out_writes_bytes_(BufferLength) UCHAR* Buffer, _In_ SIZE_T BufferLength);

private:
    VOID EncodeFrame(_In_ ULONG SampleBits, _Out_writes_bytes_(8) UCHAR* Frame);

    ULONG   m_Channels;
    ULONG   m_BytesPerSample;
    ULONG   m_FrameSize;
    BOOLEAN m_IsFloat;
    BOOLEAN m_Priming;
    BOOLEAN m_Opened;
    UCHAR   m_PartialFrame[8];
    ULONG   m_PartialFrameBytes;
};

#endif // _HUSHWAVE_HUSHRING_H_
