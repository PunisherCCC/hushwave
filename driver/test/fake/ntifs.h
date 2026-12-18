// Minimal user-mode stand-ins for the kernel declarations hushring.cpp uses,
// so its data path can be unit-tested on any OS (see test_hushring.cpp).
#pragma once
#include <cassert>
#define NT_ASSERT(x) assert(x)
#define __analysis_assume(x)
#include <cstdint>
#include <cstring>
#include <cstddef>
#include <atomic>

typedef uint8_t UCHAR; typedef int16_t SHORT; typedef uint32_t ULONG; typedef int32_t LONG;
typedef int64_t LONG64; typedef uint64_t ULONG64; typedef size_t SIZE_T; typedef unsigned char BOOLEAN;
typedef void VOID; typedef void* PVOID; typedef void* HANDLE; typedef LONG NTSTATUS;
#define TRUE 1
#define FALSE 0
#define NT_SUCCESS(s) ((s) >= 0)
#define STATUS_SUCCESS 0
#define STATUS_NOT_SUPPORTED ((NTSTATUS)0xC00000BB)
#define STATUS_INSUFFICIENT_RESOURCES ((NTSTATUS)0xC000009A)
#define STATUS_OBJECT_TYPE_MISMATCH ((NTSTATUS)0xC0000024)
#define C_ASSERT(e) static_assert(e, #e)
#ifdef _MSC_VER
// MSVC: SAL annotations and __forceinline are built in.
#include <sal.h>
#include <intrin.h>
#else
#define _In_
#define _Out_
#define _Outptr_
#define _Out_writes_bytes_(n)
#define __forceinline inline
#endif
#define PAGED_CODE()
#define RtlCopyMemory memcpy
#define RtlZeroMemory(p, n) memset((p), 0, (n))
#define KeMemoryBarrier() std::atomic_thread_fence(std::memory_order_seq_cst)
#ifdef _MSC_VER
inline LONG64 InterlockedExchange64(volatile LONG64* p, LONG64 v) { return _InterlockedExchange64((volatile long long*)p, v); }
inline LONG InterlockedExchange(volatile LONG* p, LONG v) { return (LONG)_InterlockedExchange((volatile long*)p, (long)v); }
inline LONG64 InterlockedIncrement64(volatile LONG64* p) { return _InterlockedIncrement64((volatile long long*)p); }
inline PVOID InterlockedExchangePointer(PVOID volatile* p, PVOID v) { return _InterlockedExchangePointer(p, v); }
// Test harness only: the producer's release store of the write position.
inline void TestStoreRelease64(volatile LONG64* p, LONG64 v) { std::atomic_thread_fence(std::memory_order_release); *p = v; }
#else
inline LONG64 InterlockedExchange64(volatile LONG64* p, LONG64 v) { return __atomic_exchange_n(p, v, __ATOMIC_SEQ_CST); }
inline LONG InterlockedExchange(volatile LONG* p, LONG v) { return __atomic_exchange_n(p, v, __ATOMIC_SEQ_CST); }
inline LONG64 InterlockedIncrement64(volatile LONG64* p) { return __atomic_add_fetch(p, 1, __ATOMIC_SEQ_CST); }
inline PVOID InterlockedExchangePointer(PVOID volatile* p, PVOID v) { return __atomic_exchange_n(p, v, __ATOMIC_SEQ_CST); }
// Test harness only: the producer's release store of the write position.
inline void TestStoreRelease64(volatile LONG64* p, LONG64 v) { __atomic_store_n(p, v, __ATOMIC_RELEASE); }
#endif

// Ring creation is kernel-only; the harness installs its own header instead.
#define HUSHRING_TEST_NO_KERNEL 1
