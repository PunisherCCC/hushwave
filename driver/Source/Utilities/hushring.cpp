/*++

Copyright (c) Hushwave.

Module Name:

    hushring.cpp

Abstract:

    Shared-memory ring buffer consumer. See hushring.h for the layout.

    The section is pagefile-backed, mapped into system space and then
    locked with an MDL so that the capture path can read it at
    DISPATCH_LEVEL. No floating-point instructions are used: samples are
    converted with integer arithmetic on their IEEE-754 bit patterns.

--*/

#include <ntifs.h>
#include "hushring.h"

#define HUSH_RING_POOLTAG 'gRhH'

static PHUSH_RING_HEADER    g_Header        = NULL;   // NULL when unavailable

#ifndef HUSHRING_TEST_NO_KERNEL
static HANDLE               g_SectionHandle = NULL;
static PVOID                g_SectionObject = NULL;
static PVOID                g_SystemView    = NULL;
static PMDL                 g_Mdl           = NULL;
#endif

#ifndef HUSHRING_TEST_NO_KERNEL

//=============================================================================
// Ring creation / destruction (PASSIVE_LEVEL)
//=============================================================================

#pragma code_seg("PAGE")
static
NTSTATUS
HushRingBuildSecurity
(
    _Out_ PSECURITY_DESCRIPTOR  Sd,
    _Outptr_ PACL*              Acl
)
{
    PAGED_CODE();

    NTSTATUS status;
    PSID     system = SeExports->SeLocalSystemSid;
    PSID     admins = SeExports->SeAliasAdminsSid;
    PSID     world  = SeExports->SeWorldSid;
    ULONG    aclSize = sizeof(ACL)
                     + 3 * (sizeof(ACCESS_ALLOWED_ACE) - sizeof(ULONG))
                     + RtlLengthSid(system) + RtlLengthSid(admins) + RtlLengthSid(world);

    *Acl = NULL;

    PACL acl = (PACL)ExAllocatePool2(POOL_FLAG_PAGED, aclSize, HUSH_RING_POOLTAG);
    if (acl == NULL)
    {
        return STATUS_INSUFFICIENT_RESOURCES;
    }

    status = RtlCreateAcl(acl, aclSize, ACL_REVISION);
    if (NT_SUCCESS(status))
    {
        status = RtlAddAccessAllowedAce(acl, ACL_REVISION, SECTION_ALL_ACCESS, system);
    }
    if (NT_SUCCESS(status))
    {
        status = RtlAddAccessAllowedAce(acl, ACL_REVISION, SECTION_ALL_ACCESS, admins);
    }
    if (NT_SUCCESS(status))
    {
        // Any user-mode process of the interactive user may open and map it.
        status = RtlAddAccessAllowedAce(acl, ACL_REVISION,
                                        SECTION_QUERY | SECTION_MAP_READ | SECTION_MAP_WRITE,
                                        world);
    }
    if (NT_SUCCESS(status))
    {
        status = RtlCreateSecurityDescriptor(Sd, SECURITY_DESCRIPTOR_REVISION);
    }
    if (NT_SUCCESS(status))
    {
        status = RtlSetDaclSecurityDescriptor(Sd, TRUE, acl, FALSE);
    }

    if (!NT_SUCCESS(status))
    {
        ExFreePoolWithTag(acl, HUSH_RING_POOLTAG);
        return status;
    }

    *Acl = acl;
    return STATUS_SUCCESS;
}

#pragma code_seg("PAGE")
NTSTATUS
HushRingInitialize()
{
    PAGED_CODE();

    NTSTATUS            status;
    SECURITY_DESCRIPTOR sd;
    PACL                acl = NULL;
    UNICODE_STRING      name = RTL_CONSTANT_STRING(L"\\BaseNamedObjects\\HushwaveMicRing");
    OBJECT_ATTRIBUTES   oa;
    LARGE_INTEGER       size;
    SIZE_T              viewSize = 0;
    PVOID               locked = NULL;

    if (g_Header != NULL)
    {
        return STATUS_SUCCESS;
    }

    status = HushRingBuildSecurity(&sd, &acl);
    if (!NT_SUCCESS(status))
    {
        goto Fail;
    }

    InitializeObjectAttributes(&oa, &name, OBJ_KERNEL_HANDLE | OBJ_OPENIF, NULL, &sd);
    size.QuadPart = HUSH_RING_BYTES;

    // The section copies the security descriptor; the ACL can be freed after.
    status = ZwCreateSection(&g_SectionHandle,
                             SECTION_ALL_ACCESS,
                             &oa,
                             &size,
                             PAGE_READWRITE,
                             SEC_COMMIT,
                             NULL);
    ExFreePoolWithTag(acl, HUSH_RING_POOLTAG);
    acl = NULL;
    if (!NT_SUCCESS(status))
    {
        g_SectionHandle = NULL;
        goto Fail;
    }

    status = ObReferenceObjectByHandle(g_SectionHandle,
                                       SECTION_MAP_READ | SECTION_MAP_WRITE,
                                       NULL,
                                       KernelMode,
                                       &g_SectionObject,
                                       NULL);
    if (!NT_SUCCESS(status))
    {
        g_SectionObject = NULL;
        goto Fail;
    }

    status = MmMapViewInSystemSpace(g_SectionObject, &g_SystemView, &viewSize);
    if (!NT_SUCCESS(status))
    {
        g_SystemView = NULL;
        goto Fail;
    }
    if (viewSize < HUSH_RING_BYTES)
    {
        // A pre-existing object with the same name but the wrong size.
        status = STATUS_OBJECT_TYPE_MISMATCH;
        goto Fail;
    }

    // Lock the pages so the ring can be read at DISPATCH_LEVEL.
    g_Mdl = IoAllocateMdl(g_SystemView, HUSH_RING_BYTES, FALSE, FALSE, NULL);
    if (g_Mdl == NULL)
    {
        status = STATUS_INSUFFICIENT_RESOURCES;
        goto Fail;
    }
    __try
    {
        MmProbeAndLockPages(g_Mdl, KernelMode, IoWriteAccess);
    }
    __except (EXCEPTION_EXECUTE_HANDLER)
    {
        status = GetExceptionCode();
        IoFreeMdl(g_Mdl);
        g_Mdl = NULL;
        goto Fail;
    }

    locked = MmGetSystemAddressForMdlSafe(g_Mdl, NormalPagePriority | MdlMappingNoExecute);
    if (locked == NULL)
    {
        status = STATUS_INSUFFICIENT_RESOURCES;
        goto Fail;
    }

    {
        PHUSH_RING_HEADER header = (PHUSH_RING_HEADER)locked;
        if (header->Magic != HUSH_RING_MAGIC ||
            header->Version != HUSH_RING_VERSION ||
            header->Capacity != HUSH_RING_CAPACITY)
        {
            RtlZeroMemory(locked, HUSH_RING_BYTES);
            header->Version    = HUSH_RING_VERSION;
            header->Capacity   = HUSH_RING_CAPACITY;
            header->SampleRate = HUSH_RING_SAMPLE_RATE;
            KeMemoryBarrier();
            header->Magic      = HUSH_RING_MAGIC;
        }
        header->Active = 0;
        KeMemoryBarrier();
        InterlockedExchangePointer((PVOID volatile*)&g_Header, header);
    }

    return STATUS_SUCCESS;

Fail:
    if (acl != NULL)
    {
        ExFreePoolWithTag(acl, HUSH_RING_POOLTAG);
    }
    HushRingShutdown();
    return status;
}

#pragma code_seg("PAGE")
VOID
HushRingShutdown()
{
    PAGED_CODE();

    InterlockedExchangePointer((PVOID volatile*)&g_Header, NULL);

    if (g_Mdl != NULL)
    {
        // Also releases the system mapping made by MmGetSystemAddressForMdlSafe.
        if (g_Mdl->MdlFlags & MDL_PAGES_LOCKED)
        {
            MmUnlockPages(g_Mdl);
        }
        IoFreeMdl(g_Mdl);
        g_Mdl = NULL;
    }
    if (g_SystemView != NULL)
    {
        MmUnmapViewInSystemSpace(g_SystemView);
        g_SystemView = NULL;
    }
    if (g_SectionObject != NULL)
    {
        ObDereferenceObject(g_SectionObject);
        g_SectionObject = NULL;
    }
    if (g_SectionHandle != NULL)
    {
        ZwClose(g_SectionHandle);
        g_SectionHandle = NULL;
    }
}

#endif // HUSHRING_TEST_NO_KERNEL

//=============================================================================
// Integer-only sample conversion
//=============================================================================

#pragma code_seg()
// Convert the bit pattern of an IEEE-754 float to a Q31 value clamped to
// [-1, 1). NaN becomes 0, +/-Inf saturates.
static __forceinline LONG
FloatBitsToQ31(_In_ ULONG Bits)
{
    ULONG sign = Bits >> 31;
    ULONG exp  = (Bits >> 23) & 0xFF;
    ULONG mant = (Bits & 0x7FFFFF) | 0x800000;
    ULONG mag;

    if (exp == 0xFF && (Bits & 0x7FFFFF) != 0)
    {
        return 0;                       // NaN
    }
    if (exp >= 127)
    {
        mag = 0x7FFFFFFF;               // |x| >= 1 (or Inf): saturate
    }
    else if (exp >= 119)
    {
        mag = mant << (exp - 119);      // at most 24 + 7 = 31 bits
    }
    else if (exp > 95)                  // 96..118: shift right by 1..23
    {
        mag = mant >> (119 - exp);
    }
    else
    {
        mag = 0;                        // |x| < 2^-31
    }
    return sign ? -(LONG)mag : (LONG)mag;
}

#pragma code_seg()
static __forceinline ULONG
SanitizeFloatBits(_In_ ULONG Bits)
{
    // NaN / Inf become 0.0f; |x| >= 1 saturates to +/-1.0f, so the endpoint
    // never emits more than full scale whatever is in the ring.
    ULONG exp = (Bits >> 23) & 0xFF;
    if (exp == 0xFF)
    {
        return 0;
    }
    if (exp >= 127)
    {
        return (Bits & 0x80000000UL) | 0x3F800000UL;
    }
    return Bits;
}

// Position difference a - b without signed overflow: the ring header is
// writable by user mode, so the positions may hold any value.
static __forceinline LONG64
PosDiff(_In_ LONG64 A, _In_ LONG64 B)
{
    return (LONG64)((ULONG64)A - (ULONG64)B);
}

//=============================================================================
// HushRingSource
//=============================================================================

#pragma code_seg()
HushRingSource::HushRingSource()
    : m_Channels(0),
      m_BytesPerSample(0),
      m_FrameSize(0),
      m_IsFloat(FALSE),
      m_Priming(TRUE),
      m_Opened(FALSE),
      m_PartialFrameBytes(0)
{
    RtlZeroMemory(m_PartialFrame, sizeof(m_PartialFrame));
}

#pragma code_seg("PAGE")
NTSTATUS
HushRingSource::Init
(
    _In_ ULONG   Channels,
    _In_ ULONG   BitsPerSample,
    _In_ BOOLEAN IsFloat
)
{
    PAGED_CODE();

    if (Channels < 1 || Channels > 2)
    {
        return STATUS_NOT_SUPPORTED;
    }
    if (IsFloat ? (BitsPerSample != 32) : (BitsPerSample != 16 && BitsPerSample != 32))
    {
        return STATUS_NOT_SUPPORTED;
    }
    m_Channels          = Channels;
    m_BytesPerSample    = BitsPerSample / 8;
    m_FrameSize         = m_Channels * m_BytesPerSample;
    m_IsFloat           = IsFloat;
    m_Priming           = TRUE;
    m_PartialFrameBytes = 0;
    return STATUS_SUCCESS;
}

#pragma code_seg()
VOID
HushRingSource::Open()
{
    PHUSH_RING_HEADER h = g_Header;
    m_Priming = TRUE;
    m_PartialFrameBytes = 0;
    m_Opened = TRUE;
    if (h != NULL)
    {
        // Start from "now": never play audio that queued up while nobody
        // was listening.
        LONG64 w = h->WritePos;
        KeMemoryBarrier();
        InterlockedExchange64(&h->ReadPos, w);
        InterlockedExchange(&h->Active, 1);
    }
}

#pragma code_seg()
VOID
HushRingSource::Close()
{
    PHUSH_RING_HEADER h = g_Header;
    if (m_Opened && h != NULL)
    {
        InterlockedExchange(&h->Active, 0);
    }
    m_Opened = FALSE;
}

#pragma code_seg()
VOID
HushRingSource::EncodeFrame
(
    _In_ ULONG SampleBits,
    _Out_writes_bytes_(8) UCHAR* Frame
)
{
    // Guaranteed by Init.
    NT_ASSERT(m_Channels >= 1 && m_FrameSize <= 8);
    __analysis_assume(m_Channels >= 1 && m_FrameSize <= 8);
    for (ULONG c = 0; c < m_Channels; c++)
    {
        UCHAR* dst = Frame + c * m_BytesPerSample;
        if (m_IsFloat)
        {
            ULONG v = SanitizeFloatBits(SampleBits);
            RtlCopyMemory(dst, &v, 4);
        }
        else if (m_BytesPerSample == 2)
        {
            LONG q = FloatBitsToQ31(SampleBits);
            // Round to 16 bits with saturation.
            LONG s = (q >= 0x7FFF8000) ? 0x7FFF : (LONG)((q + 0x8000) >> 16);
            SHORT v = (SHORT)s;
            RtlCopyMemory(dst, &v, 2);
        }
        else
        {
            LONG v = FloatBitsToQ31(SampleBits);
            RtlCopyMemory(dst, &v, 4);
        }
    }
}

#pragma code_seg()
VOID
HushRingSource::Generate
(
    _Out_writes_bytes_(BufferLength) UCHAR* Buffer,
    _In_ SIZE_T BufferLength
)
{
    PHUSH_RING_HEADER h = g_Header;
    UCHAR*            out = Buffer;
    SIZE_T            length = BufferLength;
    LONG64            r = 0;
    LONG64            w = 0;
    const ULONG*      data = NULL;
    ULONG             mask = HUSH_RING_CAPACITY - 1;
    BOOLEAN           underrun = FALSE;

    if (m_FrameSize == 0)
    {
        RtlZeroMemory(Buffer, BufferLength);
        return;
    }

    // Finish a frame that was split by the previous call.
    if (m_PartialFrameBytes != 0)
    {
        ULONG  offset = m_FrameSize - m_PartialFrameBytes;
        SIZE_T n = (m_PartialFrameBytes < length) ? m_PartialFrameBytes : length;
        RtlCopyMemory(out, m_PartialFrame + offset, n);
        out += n;
        length -= n;
        m_PartialFrameBytes -= (ULONG)n;
    }
    if (length == 0)
    {
        return;
    }

    if (h != NULL)
    {
        data = (const ULONG*)((const UCHAR*)h + HUSH_RING_HEADER_BYTES);
        w = h->WritePos;
        KeMemoryBarrier();
        r = h->ReadPos;

        LONG64 avail = PosDiff(w, r);
        if (avail < 0 || avail > (LONG64)HUSH_RING_CAPACITY)
        {
            // Producer restarted or fell far behind: resynchronise.
            r = w;
            avail = 0;
            m_Priming = TRUE;
        }
        if (m_Priming && avail >= (LONG64)HUSH_RING_PRIME_SAMPLES)
        {
            m_Priming = FALSE;
        }
        if (!m_Priming && avail > (LONG64)HUSH_RING_TRIM_SAMPLES)
        {
            r = PosDiff(w, (LONG64)HUSH_RING_PRIME_SAMPLES);
            InterlockedIncrement64(&h->Trims);
        }
    }

    SIZE_T frames = length / m_FrameSize;
    SIZE_T rest   = length % m_FrameSize;
    SIZE_T total  = frames + (rest ? 1 : 0);
    UCHAR  frame[8];

    for (SIZE_T i = 0; i < total; i++)
    {
        ULONG bits = 0;
        if (data != NULL && !m_Priming)
        {
            if (PosDiff(w, r) > 0)
            {
                bits = data[(ULONG)r & mask];
                r = PosDiff(r, -1);
            }
            else
            {
                underrun = TRUE;
                m_Priming = TRUE;
            }
        }
        if (i < frames)
        {
            EncodeFrame(bits, out);
            out += m_FrameSize;
        }
        else
        {
            // Last, partial frame: emit its head now, keep the tail.
            EncodeFrame(bits, frame);
            RtlCopyMemory(out, frame, rest);
            RtlCopyMemory(m_PartialFrame, frame, m_FrameSize);
            m_PartialFrameBytes = m_FrameSize - (ULONG)rest;
        }
    }

    if (h != NULL)
    {
        KeMemoryBarrier();
        InterlockedExchange64(&h->ReadPos, r);
        if (underrun)
        {
            InterlockedIncrement64(&h->Underruns);
        }
    }
}
