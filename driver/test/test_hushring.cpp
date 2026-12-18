// User-mode unit test of the driver's ring consumer (HushRingSource).
// Build and run:  g++ -std=c++17 -O1 -Ifake -I../Source/Utilities test_hushring.cpp -o t && ./t
// (run.sh does this). The kernel-only parts of hushring.cpp are excluded via
// HUSHRING_TEST_NO_KERNEL, defined by fake/ntifs.h.

#include "../Source/Utilities/hushring.cpp"
#include <cstdio>
#include <cstdlib>
#include <vector>
#include <cmath>

static int failures = 0;
#define CHECK(c) do { if (!(c)) { std::printf("FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); failures++; } } while (0)

struct Ring {
    std::vector<uint64_t> mem;
    PHUSH_RING_HEADER h;
    float* data;
    Ring() : mem(HUSH_RING_BYTES / 8 + 8, 0) {
        h = (PHUSH_RING_HEADER)mem.data();
        h->Magic = HUSH_RING_MAGIC; h->Version = HUSH_RING_VERSION;
        h->Capacity = HUSH_RING_CAPACITY; h->SampleRate = HUSH_RING_SAMPLE_RATE;
        data = (float*)((UCHAR*)h + HUSH_RING_HEADER_BYTES);
        g_Header = h;
    }
    ~Ring() { g_Header = NULL; }
    // Engine side (mirrors engine/src/ring.rs Producer::write).
    void push(const float* s, size_t n) {
        for (size_t i = 0; i < n; i++) data[(h->WritePos + i) & (HUSH_RING_CAPACITY - 1)] = s[i];
        TestStoreRelease64(&h->WritePos, h->WritePos + (LONG64)n);
    }
    void push_ramp(size_t n, float& next) {
        std::vector<float> v(n);
        for (auto& x : v) { x = next; next += 1.0f / 65536.0f; if (next > 0.9f) next = -0.9f; }
        push(v.data(), n);
    }
};

static float f32_at(const UCHAR* p) { float f; std::memcpy(&f, p, 4); return f; }
static int16_t i16_at(const UCHAR* p) { int16_t v; std::memcpy(&v, p, 2); return v; }

static void test_layout() {
    CHECK(offsetof(HUSH_RING_HEADER, WritePos) == 64);
    CHECK(offsetof(HUSH_RING_HEADER, ReadPos) == 128);
    CHECK(offsetof(HUSH_RING_HEADER, Underruns) == 136);
    CHECK(offsetof(HUSH_RING_HEADER, Trims) == 144);
    CHECK(offsetof(HUSH_RING_HEADER, Active) == 152);
    CHECK(sizeof(HUSH_RING_HEADER) == 192);
}

static void test_open_close_and_priming() {
    Ring r;
    float next = 0;
    r.push_ramp(5000, next);                      // stale audio
    HushRingSource s;
    CHECK(NT_SUCCESS(s.Init(2, 32, TRUE)));
    s.Open();
    CHECK(r.h->Active == 1);
    CHECK(r.h->ReadPos == r.h->WritePos);         // stale data skipped

    std::vector<UCHAR> buf(480 * 8, 0xAB);
    r.push_ramp(500, next);                       // below prime level
    s.Generate(buf.data(), buf.size());
    bool silent = true;
    for (auto b : buf) silent &= (b == 0);
    CHECK(silent);
    CHECK(r.h->ReadPos == r.h->WritePos - 500);   // nothing consumed while priming

    s.Close();
    CHECK(r.h->Active == 0);
}

static void test_float_stereo_stream_with_odd_splits() {
    Ring r;
    HushRingSource s;
    CHECK(NT_SUCCESS(s.Init(2, 32, TRUE)));
    s.Open();
    float next = 0.0f;
    // Remember exactly what was pushed.
    std::vector<float> pushed;
    auto push = [&](size_t n) {
        std::vector<float> v(n);
        for (auto& x : v) { x = next; next += 1.0f / 65536.0f; if (next > 0.9f) next -= 1.8f; }
        pushed.insert(pushed.end(), v.begin(), v.end());
        r.push(v.data(), n);
    };
    push(960);
    std::vector<UCHAR> out;
    unsigned seed = 1;
    // Consume ~ 10 s with random byte counts while producing in 480 blocks.
    for (int iter = 0; iter < 2000; iter++) {
        if (r.h->WritePos - r.h->ReadPos < 960) push(480);
        seed = seed * 1103515245u + 12345u;
        size_t n = 1 + (seed >> 16) % 1500;      // arbitrary, not frame aligned
        size_t before = out.size();
        out.resize(before + n);
        s.Generate(out.data() + before, n);
    }
    // Every complete frame must be (x, x) with x the next pushed sample.
    size_t frames = out.size() / 8;
    size_t errors = 0;
    for (size_t i = 0; i < frames; i++) {
        float l = f32_at(&out[i * 8]), rr = f32_at(&out[i * 8 + 4]);
        if (l != rr || l != pushed[i]) errors++;
    }
    CHECK(errors == 0);
    CHECK(r.h->Underruns == 0);
    CHECK(r.h->Trims == 0);
}

static void test_pcm16_mono_values() {
    Ring r;
    HushRingSource s;
    CHECK(NT_SUCCESS(s.Init(1, 16, FALSE)));
    s.Open();
    std::vector<float> v(800, 0.0f);
    v[0] = 0.5f; v[1] = -0.5f; v[2] = 1.5f; v[3] = -2.0f; v[4] = NAN; v[5] = 1.0f / 32768.0f;
    r.push(v.data(), v.size());
    std::vector<UCHAR> buf(12);
    s.Generate(buf.data(), buf.size());
    CHECK(i16_at(&buf[0]) == 16384);
    CHECK(i16_at(&buf[2]) == -16384);
    CHECK(i16_at(&buf[4]) == 32767);
    CHECK(i16_at(&buf[6]) == -32768);
    CHECK(i16_at(&buf[8]) == 0);
    CHECK(i16_at(&buf[10]) == 1);
}

static void test_float_sanitizes() {
    Ring r;
    HushRingSource s;
    CHECK(NT_SUCCESS(s.Init(1, 32, TRUE)));
    s.Open();
    std::vector<float> v(800, 0.25f);
    v[0] = INFINITY; v[1] = NAN; v[3] = 3.5f; v[4] = -1e30f; v[5] = -0.75f;
    r.push(v.data(), v.size());
    std::vector<UCHAR> buf(24);
    s.Generate(buf.data(), buf.size());
    CHECK(f32_at(&buf[0]) == 0.0f);
    CHECK(f32_at(&buf[4]) == 0.0f);
    CHECK(f32_at(&buf[8]) == 0.25f);
    CHECK(f32_at(&buf[12]) == 1.0f);              // loud values saturate
    CHECK(f32_at(&buf[16]) == -1.0f);
    CHECK(f32_at(&buf[20]) == -0.75f);
}

static void test_underrun_then_recover() {
    Ring r;
    HushRingSource s;
    CHECK(NT_SUCCESS(s.Init(1, 32, TRUE)));
    s.Open();
    std::vector<float> v(720, 0.5f);
    r.push(v.data(), v.size());
    std::vector<UCHAR> buf(1000 * 4);
    s.Generate(buf.data(), buf.size());          // 720 real + 280 silent
    CHECK(f32_at(&buf[719 * 4]) == 0.5f);
    CHECK(f32_at(&buf[720 * 4]) == 0.0f);
    CHECK(f32_at(&buf[999 * 4]) == 0.0f);
    CHECK(r.h->Underruns == 1);
    // Re-primes: 100 samples are not enough to restart.
    r.push(v.data(), 100);
    s.Generate(buf.data(), 40);
    CHECK(f32_at(&buf[0]) == 0.0f);
    r.push(v.data(), 700);
    s.Generate(buf.data(), 40);
    CHECK(f32_at(&buf[0]) == 0.5f);
}

static void test_trim_bounds_latency() {
    Ring r;
    HushRingSource s;
    CHECK(NT_SUCCESS(s.Init(1, 32, TRUE)));
    s.Open();
    std::vector<float> v(3000, 0.1f);
    r.push(v.data(), v.size());
    std::vector<UCHAR> buf(4);
    s.Generate(buf.data(), buf.size());
    CHECK(r.h->Trims == 1);
    CHECK(r.h->WritePos - r.h->ReadPos == (LONG64)HUSH_RING_PRIME_SAMPLES - 1);
}

static void test_no_ring_gives_silence() {
    g_Header = NULL;
    HushRingSource s;
    CHECK(NT_SUCCESS(s.Init(2, 16, FALSE)));
    s.Open();
    std::vector<UCHAR> buf(100, 0xFF);
    s.Generate(buf.data(), buf.size());
    bool silent = true;
    for (auto b : buf) silent &= (b == 0);
    CHECK(silent);
    s.Close();
}

static void test_rejects_formats() {
    HushRingSource s;
    CHECK(!NT_SUCCESS(s.Init(3, 16, FALSE)));
    CHECK(!NT_SUCCESS(s.Init(2, 24, FALSE)));
    CHECK(!NT_SUCCESS(s.Init(2, 64, TRUE)));
    CHECK(NT_SUCCESS(s.Init(2, 32, FALSE)));
}

// The ring is writable by any user-mode process, so the consumer must stay
// in bounds and emit bounded audio whatever the header and data contain.
// Random hostile positions, random sample bits, random formats and buffer
// sizes, the ring vanishing and reappearing. Run under AddressSanitizer by
// run.cmd as well.
static void test_fuzz_hostile_ring() {
    Ring r;
    uint64_t seed = 0x9E3779B97F4A7C15ull;
    auto rnd = [&]() {
        seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17;
        return seed;
    };
    const LONG64 edges[] = {
        0, 1, -1, (LONG64)0x7FFFFFFFFFFFFFFFll, (LONG64)(-0x7FFFFFFFFFFFFFFFll - 1),
        (LONG64)HUSH_RING_CAPACITY, -(LONG64)HUSH_RING_CAPACITY, 720, 1440, 1441,
    };
    const ULONG formats[][3] = { {1, 16, 0}, {2, 16, 0}, {1, 32, 0}, {2, 32, 0}, {1, 32, 1}, {2, 32, 1} };
    HushRingSource s;
    size_t bad_samples = 0, guard_hits = 0;
    for (int iter = 0; iter < 200000; iter++) {
        uint64_t op = rnd() % 16;
        if (op == 0) {
            const ULONG* f = formats[rnd() % 6];
            s.Close();
            if (NT_SUCCESS(s.Init(f[0], f[1], (BOOLEAN)f[2]))) s.Open();
        } else if (op == 1) {
            r.h->WritePos = (rnd() & 1) ? edges[rnd() % 10] : (LONG64)rnd();
        } else if (op == 2) {
            r.h->ReadPos = (rnd() & 1) ? edges[rnd() % 10] : (LONG64)rnd();
        } else if (op == 3) {
            r.h->WritePos = r.h->ReadPos + (LONG64)(rnd() % 4000) - 1000;
        } else if (op == 4) {
            g_Header = (rnd() & 3) ? r.h : NULL;
        } else if (op <= 7) {
            for (int k = 0; k < 64; k++) {
                uint32_t bits = (uint32_t)rnd();
                std::memcpy(&r.data[rnd() % HUSH_RING_CAPACITY], &bits, 4);
            }
            r.h->WritePos += (LONG64)(rnd() % 960);
        } else {
            size_t n = (size_t)(rnd() % 5000);
            std::vector<UCHAR> buf(n + 16, 0xCD);
            s.Generate(buf.data(), n);
            for (size_t i = n; i < n + 16; i++) guard_hits += (buf[i] != 0xCD);
            // Float streams must hold finite samples within [-1, 1].
            // (Integer formats are bounded by construction.)
        }
    }
    // Float output check on a hostile but well-positioned stream.
    g_Header = r.h;
    CHECK(NT_SUCCESS(s.Init(1, 32, TRUE)));
    s.Open();
    for (int iter = 0; iter < 2000; iter++) {
        for (int k = 0; k < 480; k++) {
            uint32_t bits = (uint32_t)rnd();
            std::memcpy(&r.data[(r.h->WritePos + k) & (HUSH_RING_CAPACITY - 1)], &bits, 4);
        }
        r.h->WritePos += 480;
        std::vector<UCHAR> buf(480 * 4);
        s.Generate(buf.data(), buf.size());
        for (size_t i = 0; i < 480; i++) {
            float f = f32_at(&buf[i * 4]);
            if (!(f >= -1.0f && f <= 1.0f)) bad_samples++;
        }
    }
    CHECK(guard_hits == 0);
    CHECK(bad_samples == 0);
    s.Close();
}

int main() {
    test_layout();
    test_open_close_and_priming();
    test_float_stereo_stream_with_odd_splits();
    test_pcm16_mono_values();
    test_float_sanitizes();
    test_underrun_then_recover();
    test_trim_bounds_latency();
    test_no_ring_gives_silence();
    test_rejects_formats();
    test_fuzz_hostile_ring();
    if (failures) { std::printf("%d failure(s)\n", failures); return 1; }
    std::printf("hushring: all tests passed\n");
    return 0;
}
