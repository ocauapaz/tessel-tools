// Exact text search in VRAM. The host side is src/gpu/engine.rs; the layout of the pool is src/gpu/layout.rs.
//
// Layout. A text stands in whole chunks of CHUNK bytes that follow one another. 32 chunks are a tile, and vector k (16 bytes)
// of all 32 chunks lies in one row of 512 bytes, so a warp reads whole cache lines while each of its threads walks through
// its own chunk. The pool is made of blocks, which are allocations of their own.
//
// What holds for each text: its last byte is a newline, and newlines fill the rest of its last chunk. So no line and no match
// goes from one text into the next one, whatever stands there: another text, one that was freed, or nothing at all.
//
// Result: the start of each line that matches, as a place in the texts that were asked for, put one after the other in
// chunks. The same line can come twice. "more" holds the lines that no thread could read to their end: PCRE2 decides them.
typedef unsigned char u8;
typedef unsigned short u16;
typedef unsigned int u32;
typedef unsigned long long u64;

#ifndef CHUNK
#define CHUNK 2048
#endif
#define VECTORS (CHUNK / 16)
// Vectors that a thread reads past its chunk to end its last line. A thread needs about 65 clocks for a byte here.
#define REACH (VECTORS < 16 ? VECTORS : 16)
#define NONE 0xffffffffu
// Blocks of the pool at most: BLOCKS in src/gpu/layout.rs.
#define BLOCKS 256

// How far each block of the pool stands from the first one, in vectors. 0 where there is no block.
extern "C" {
__constant__ long long block_at[BLOCKS];
}

struct Common {
    const uint4* text;  // the first block of the pool
    uint2* meta;        // for each chunk: how many bytes before it the line starts that comes in (0: none), and its bytes of text
    const u32* list;    // the chunks to search, in the order of the texts that were asked for
    u32* out;           // results, in VRAM
    u32* more;          // lines for PCRE2, in VRAM
    u32* host;          // both once more, in host memory
    u32* more_host;
    u32* state;         // VRAM: [0] results so far, [1] blocks that are done, [2] entries of more
    u32* flag;          // host memory: [0] the request that is done, [1] results, [2] entries of more
    u32 first;          // the place in the list where this launch begins
    u32 chunks;         // the length of the list
    u32 blocks;         // thread blocks of all launches of this search
    u32 cap;
    u32 more_cap;
    u32 number;         // of the request
    u32 shift;          // a block of the pool has 1 << shift chunks
    u32 last;           // whether the end of these launches is the end of the request
};

__device__ __forceinline__ const uint4* vector_of(const Common& p, u32 chunk) {
    u32 in = chunk & ((1u << p.shift) - 1);
    return p.text + block_at[chunk >> p.shift] + (in >> 5) * (32 * VECTORS) + (in & 31);
}

// Word i of a vector. An array with a computed index would stand in local memory.
__device__ __forceinline__ u32 word(uint4 v, u32 i) { return i < 2 ? (i ? v.y : v.x) : (i == 2 ? v.z : v.w); }

// 0x80 in each byte that is a newline.
__device__ __forceinline__ u32 newlines(u32 w) {
    u32 x = w ^ 0x0a0a0a0au;
    return ~(((x & 0x7f7f7f7fu) + 0x7f7f7f7fu) | x | 0x7f7f7f7fu);
}

// How many bytes of the first "end" bytes of a vector stand up to and with the last newline: 0 when there is none.
__device__ __forceinline__ u32 after_newline(uint4 v, u32 end) {
    for (int i = 3; i >= 0; i--) {
        u32 n = newlines(word(v, i));
        if (end < (u32)i * 4 + 4) n = end <= (u32)i * 4 ? 0 : n & ((1u << (8 * (end - i * 4))) - 1);
        if (n) return i * 4 + (39 - __clz(n)) / 8;
    }
    return 0;
}

__device__ __forceinline__ bool has_newline(uint4 v) {
    u32 a = v.x ^ 0x0a0a0a0au, b = v.y ^ 0x0a0a0a0au, c = v.z ^ 0x0a0a0a0au, d = v.w ^ 0x0a0a0a0au;
    return ((((a - 0x01010101u) & ~a) | ((b - 0x01010101u) & ~b) | ((c - 0x01010101u) & ~c) | ((d - 0x01010101u) & ~d)) & 0x80808080u) != 0;
}

// The start of the line in which byte i of vector k stands, from the start of the chunk; below 0 when that line comes in.
// last: the last vector before this one that has a newline, and its number. To read it again here made the kernels 0.1 ms
// slower: a chunk with a match in each line does all of that one after the other.
struct Last {
    uint4 v;
    u32 k;
    __device__ __forceinline__ int end(u32 before) const {
        return k != NONE ? (int)(k * 16 + after_newline(v, 16)) : -(int)before;
    }
};

__device__ __forceinline__ int line_start(const Last& last, u32 before, uint4 v, u32 k, u32 i) {
    u32 n = after_newline(v, i);
    return n ? (int)(k * 16 + n) : last.end(before);
}

// false: the answer is full, so nobody reads it, and the thread stops. Without that a text of short lines that all match
// would keep the card for 20 ms: each line is an atomic operation on the same number.
__device__ __forceinline__ bool emit(const Common& p, u32 line) {
    u32 at = atomicAdd(p.state, 1);
    if (at < p.cap) p.out[at] = line;
    return at < p.cap;
}

__device__ __forceinline__ void leave(const Common& p, u32 line) {
    u32 at = atomicAdd(p.state + 2, 1);
    if (at < p.more_cap) p.more[at] = line;
}

// The last block to end copies the results to host memory and clears the counters for the next request. Only it writes there,
// 16 bytes for each thread: a store of one number from the search itself takes 36 ns of the whole card (measured).
__device__ __forceinline__ void done(const Common& p) {
    __shared__ u32 ended, results, open;
    __syncthreads();
    if (threadIdx.x == 0) {
        __threadfence();
        ended = atomicAdd(p.state + 1, 1) == p.blocks - 1;
        __threadfence();
        if (ended) {
            results = *(volatile u32*)p.state;
            open = *(volatile u32*)(p.state + 2);
        }
    }
    __syncthreads();
    if (!ended) return;
    u32 n = min(results, p.cap);
    for (u32 i = threadIdx.x; i * 4 < n; i += blockDim.x) ((uint4*)p.host)[i] = ((const uint4*)p.out)[i];
    n = min(open, p.more_cap);
    for (u32 i = threadIdx.x; i * 4 < n; i += blockDim.x) ((uint4*)p.more_host)[i] = ((const uint4*)p.more)[i];
    __threadfence_system();
    __syncthreads();
    if (threadIdx.x == 0) {
        p.state[0] = p.state[1] = p.state[2] = 0;
        if (p.last) {
            p.flag[1] = results;
            p.flag[2] = open;
            __threadfence_system();
            *(volatile u32*)p.flag = p.number;
        }
    }
}

// -------------------------------------------------------------------------------------------------- place

struct Place {
    Common c;
    const uint4* from;     // host memory: chunks one after the other
    const uint4* entries;  // host memory: for each one its chunk in the pool, then the two numbers of its meta
    u32 count;
    u32 unused;
};

// Brings chunks from host memory to their places in the pool.
extern "C" __global__ void place(const Place p) {
    u32 at = blockIdx.x * blockDim.x + threadIdx.x, i = at / VECTORS, k = at % VECTORS;
    if (i < p.count) {
        uint4 e = p.entries[i];
        ((uint4*)vector_of(p.c, e.x))[k * 32] = p.from[at];
        if (k == 0) p.c.meta[e.x] = make_uint2(e.y, e.z);
    }
    done(p.c);
}

// ---------------------------------------------------------------------------------------------- automaton

// States, the same in each table: src/gpu/automaton.rs. The byte after them is decided by the row of the state.
#define MATCHED 0  // just after the newline of a line that matches; its row is that of FRESH
#define FRESH 1    // just after another newline
#define SKIP 2     // the rest of the line cannot match
#define HIT 3      // the line matches; only a newline leads on

template <u32 WORDS>
struct Automaton {
    Common c;
    u32 count;    // words of the table
    u32 columns;
    u32 states;
    u32 usual;    // the state in the middle of most lines
    // The column of each byte, then the rows: states * columns entries. It goes with the launch, in constant memory.
    u32 words[WORDS];
};

template <typename STATE, bool DIRECT>
__device__ __forceinline__ u32 step(const STATE* table, u32 state, u32 w, u32 i, u32 columns) {
    // Direct: byte 0 is byte i of the text, byte 1 the state, which has no other bytes.
    if (DIRECT) return table[__byte_perm(w, state, 0x5540 | i)];
    return table[256 / sizeof(STATE) + state * columns + ((const u8*)table)[(w >> (8 * i)) & 255]];
}

// A chunk owns the lines that start in it. The line that comes in from the chunk before belongs to that one, which has to
// know how it ends. So that it need not read on, each chunk guesses the state in which its line comes in and goes on from
// it. Where the guess was the real state, its end holds for the owner too; else the owner reads on itself.
template <typename STATE, bool DIRECT, u32 WORDS>
__device__ __forceinline__ void automaton(const Automaton<WORDS>& p, u32* words) {
    // For each thread: the guess, and from bit 16 the state at the first newline or else at the end of the chunk.
    u32* ends = words;
    u32* rows = words + blockDim.x;
    if (DIRECT) {
        // One column for each byte, from the shorter table in constant memory.
        for (u32 i = threadIdx.x; i < p.states * 64; i += blockDim.x) {
            u32 row = 256 + (i >> 6) * p.columns, x = 0;
            #pragma unroll
            for (u32 b = 0; b < 4; b++)
                x |= (u32)((const u8*)p.words)[row + ((const u8*)p.words)[(i & 63) * 4 + b]] << (8 * b);
            rows[i] = x;
        }
    } else {
        for (u32 i = threadIdx.x; i < p.count; i += blockDim.x) rows[i] = p.words[i];
    }
    __syncthreads();
    const STATE* table = (const STATE*)rows;
    const u32* list = p.c.list + p.c.first + blockIdx.x * blockDim.x;
    u32 lane = threadIdx.x, at = p.c.first + blockIdx.x * blockDim.x + lane;
    u32 chunk = 0, state = SKIP;
    Last last = {make_uint4(0, 0, 0, 0), NONE};
    if (at < p.c.chunks) {
        chunk = list[lane];
        uint2 m = p.c.meta[chunk];
        const uint4* row = vector_of(p.c, chunk);
        u32 guess = 0;  // 0: no line comes in
        bool matched = false;
        state = FRESH;
        if (m.x) {
            uint4 v = vector_of(p.c, chunk - 1)[(VECTORS - 1) * 32];
            u32 w[4] = {v.x, v.y, v.z, v.w};
            state = p.usual;
            #pragma unroll
            for (u32 i = 0; i < 16; i++) state = step<STATE, DIRECT>(table, state, w[i >> 2], i & 3, p.columns);
            guess = state;
        }
        u32 vectors = (m.y + 15) >> 4;
        for (u32 k = 0; k < vectors; k++, row += 32) {
            uint4 v = *row;
            u32 w[4] = {v.x, v.y, v.z, v.w};
            u32 first = state, least = 0xffff;
            #pragma unroll
            for (u32 i = 0; i < 16; i++) {
                state = step<STATE, DIRECT>(table, state, w[i >> 2], i & 3, p.columns);
                least = min(least, state);
            }
            if (least == MATCHED) {
                // The same 16 bytes again, to see which newlines they were. NONE: the line that came in.
                u32 s = first, from = m.x ? NONE : 0;
                if (last.k != NONE) from = last.end(0);
                for (u32 i = 0; i < 16; i++) {
                    s = step<STATE, DIRECT>(table, s, word(v, i >> 2), i & 3, p.columns);
                    if (s > FRESH) continue;
                    if (s == MATCHED && k * 16 + i < m.y) {  // the newlines after the text are no lines
                        if (from == NONE) {
                            matched = true;
                        } else if (!emit(p.c, at * CHUNK + from)) {
                            k = vectors;
                            break;
                        }
                    }
                    from = k * 16 + i + 1;
                }
            }
            if (least <= FRESH) last.v = v, last.k = k;
        }
        ends[lane] = guess | (last.k != NONE ? (matched ? MATCHED : FRESH) : state) << 16;
        // The line goes through this chunk: its owner is another one.
        if (last.k == NONE && guess) state = SKIP;
    }
    __syncthreads();
    if (state >= HIT) {
        u32 next = chunk + 1, l = lane + 1;
        while (state > HIT && l < blockDim.x && at - lane + l < p.c.chunks && list[l] == next && (ends[l] & 0xffff) == state) {
            state = ends[l] >> 16;
            l++, next++;
        }
        if (state > HIT) {
            const uint4* row = vector_of(p.c, next);
            for (u32 k = 0; k < REACH && state > HIT; k++, row += 32) {
                uint4 v = *row;
                for (u32 i = 0; i < 16 && state > HIT; i++) state = step<STATE, DIRECT>(table, state, word(v, i >> 2), i & 3, p.columns);
            }
        }
        u32 from = at * CHUNK + last.end(0);
        if (state == HIT || state == MATCHED) emit(p.c, from);
        else if (state > HIT) leave(p.c, from);
    }
    done(p.c);
}

// Words of the table in the parameters: SMALL and LARGE in src/gpu/automaton.rs. A launch takes up to 32,764 bytes of parameters.
#define SMALL 960
#define LARGE 7680

extern "C" __global__ void direct(const Automaton<SMALL> p) {
    extern __shared__ u32 words[];
    automaton<u8, true, SMALL>(p, words);
}

extern "C" __global__ void wide(const Automaton<LARGE> p) {
    extern __shared__ u32 words[];
    automaton<u16, false, LARGE>(p, words);
}

// ------------------------------------------------------------------------------------------------- shift

struct Shift {
    Common c;
    u64 start, next, loops, ends;
    u64 from[4], to[4];  // jumps
    u32 back;            // vectors before the chunk that are read first
    u32 unused;
    u64 reads[256];
};

template <bool LOOPS, bool JUMPS>
__device__ __forceinline__ u64 move(const Shift& p, const u64* reads, u64 bits, u32 byte) {
    u64 to = (bits << 1 & p.next) | p.start;
    if (LOOPS) to |= bits & p.loops;
    if (JUMPS) {
        #pragma unroll
        for (u32 j = 0; j < 4; j++)
            if (bits & p.from[j]) to |= p.to[j];
    }
    return to & reads[byte];
}

__device__ __forceinline__ u32 byte_of(uint4 v, u32 i) { return word(v, i >> 2) >> 8 * (i & 3) & 255; }

// A chunk owns the matches that end in it. The bits that come in are those after the last "back" vectors. Without a loop
// they are exact. With one, bits can be missing: the chunk before compares, and reads on to the end of its line.
template <bool LOOPS, bool JUMPS>
__device__ __forceinline__ void shift_and(const Shift& p) {
    __shared__ u64 reads[256];
    __shared__ u64 guesses[256];
    for (u32 i = threadIdx.x; i < 256; i += blockDim.x) reads[i] = p.reads[i];
    __syncthreads();
    const u32* list = p.c.list + p.c.first + blockIdx.x * blockDim.x;
    u32 lane = threadIdx.x, at = p.c.first + blockIdx.x * blockDim.x + lane, chunk = 0;
    const uint4* top = 0;
    uint2 m = make_uint2(0, 0);
    u64 bits = 0;
    Last last = {make_uint4(0, 0, 0, 0), NONE};
    if (at < p.c.chunks) {
        chunk = list[lane];
        m = p.c.meta[chunk];
        top = vector_of(p.c, chunk);
        // From the start of the line, when that is near: what stands before it is no part of the match, nor perhaps of the text.
        u32 near = (m.x + 15) >> 4, back = min(p.back, near);
        bits = near <= p.back && (m.x & 15) == 0 ? p.start & 1 : 0;
        for (u32 k = back; k > 0; k--) {
            uint4 v = vector_of(p.c, chunk - (k + VECTORS - 1) / VECTORS)[(VECTORS - 1 - (k - 1) % VECTORS) * 32];
            #pragma unroll
            for (u32 i = 0; i < 16; i++) bits = move<LOOPS, JUMPS>(p, reads, bits, byte_of(v, i));
        }
        if (LOOPS) guesses[lane] = bits;
        const uint4* row = top;
        int found = CHUNK;
        u32 vectors = (m.y + 15) >> 4;
        for (u32 k = 0; k < vectors; k++, row += 32) {
            uint4 v = *row;
            u64 first = bits, all = 0;
            #pragma unroll
            for (u32 i = 0; i < 16; i++) {
                bits = move<LOOPS, JUMPS>(p, reads, bits, byte_of(v, i));
                all |= bits;
            }
            if (all & p.ends) {
                u64 b = first;
                for (u32 i = 0; i < 16; i++) {
                    b = move<LOOPS, JUMPS>(p, reads, b, byte_of(v, i));
                    if ((b & p.ends) && k * 16 + i < m.y) {
                        int start = line_start(last, m.x, v, k, i);
                        if (start != found && !emit(p.c, at * CHUNK + start)) {
                            k = vectors;
                            break;
                        }
                        found = start;
                    }
                }
            }
            if (has_newline(v)) last.v = v, last.k = k;
        }
    }
    if (LOOPS) {
        __syncthreads();
        // Bits that wait for a byte of the next chunk, when the line goes on there.
        if (at < p.c.chunks && bits && m.y == CHUNK && top[(VECTORS - 1) * 32].w >> 24 != 10) {
            u32 next = chunk + 1;
            bool known = lane + 1 < blockDim.x && at + 1 < p.c.chunks && list[lane + 1] == next && guesses[lane + 1] == bits;
            if (!known) {
                u32 from = at * CHUNK + last.end(m.x);
                bool open = true;
                const uint4* row = vector_of(p.c, next);
                for (u32 k = 0; k < REACH && open; k++, row += 32) {
                    uint4 v = *row;
                    for (u32 i = 0; i < 16 && open; i++) {
                        u32 byte = byte_of(v, i);
                        bits = move<LOOPS, JUMPS>(p, reads, bits, byte);
                        if (bits & p.ends) emit(p.c, from);
                        open = !(bits & p.ends) && byte != 10 && bits;
                    }
                }
                if (open) leave(p.c, from);
            }
        }
    }
    done(p.c);
}

extern "C" __global__ void shift(const Shift p) { shift_and<false, false>(p); }
extern "C" __global__ void shift_loops(const Shift p) { shift_and<true, false>(p); }
// With jumps "loops" is on, so that the bits need not be complete.
extern "C" __global__ void shift_jumps(const Shift p) { shift_and<true, true>(p); }
