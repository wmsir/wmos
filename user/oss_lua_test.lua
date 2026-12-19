-- WMOS Phase-II Real Open-Source Software Verification Payload (Lua 5.4.7)
-- Exercises closures, metatables, coroutines, string patterns, 64-bit integer math,
-- custom table sorting, and pure-Lua FIPS 180-4 SHA-256 verification.

-- 1. Closures & lexical upvalues (memoized Fibonacci)
local function make_memo_fib()
    local cache = { [0] = 0, [1] = 1 }
    local calls = 0
    local function fib(n)
        calls = calls + 1
        local cached = cache[n]
        if cached ~= nil then
            return cached
        end
        local value = fib(n - 1) + fib(n - 2)
        cache[n] = value
        return value
    end
    return fib, function() return calls end
end

local fib, fib_calls = make_memo_fib()
local fib20 = fib(20)
assert(fib20 == 6765, "closure fib(20) mismatch")
assert(fib_calls() == 39, "closure memoized call count mismatch")

-- 2. Metatables (__index, __add, __mul, __eq, __tostring)
local Vec2 = {}
Vec2.__index = Vec2

function Vec2.new(x, y)
    return setmetatable({ x = x, y = y }, Vec2)
end

function Vec2.__add(a, b)
    return Vec2.new(a.x + b.x, a.y + b.y)
end

function Vec2.__mul(a, s)
    return Vec2.new(a.x * s, a.y * s)
end

function Vec2.__eq(a, b)
    return a.x == b.x and a.y == b.y
end

function Vec2.__tostring(self)
    return string.format("(%d,%d)", self.x, self.y)
end

function Vec2:dot(other)
    return self.x * other.x + self.y * other.y
end

local v1 = Vec2.new(3, 4)
local v2 = Vec2.new(1, 2)
local v3 = (v1 + v2) * 2
local meta_val = v3:dot(Vec2.new(3, 1)) + 6
assert(v3 == Vec2.new(8, 12), "metatable __eq mismatch")
assert(tostring(v3) == "(8,12)", "metatable __tostring mismatch")
assert(meta_val == 42, "metatable dot value mismatch")

-- 3. Coroutines (cooperative producer/consumer yielding 3 values)
local co = coroutine.create(function(base)
    local acc = base
    for step = 1, 3 do
        acc = acc + step * 10
        coroutine.yield(step, acc)
    end
    return acc
end)

local coro_steps = 0
local coro_sum = 0
while coroutine.status(co) ~= "dead" do
    local ok, a, b = coroutine.resume(co, 5)
    assert(ok, "coroutine resume error")
    if b ~= nil then
        coro_steps = coro_steps + 1
        coro_sum = coro_sum + b
    else
        assert(a == 65, "coroutine return value mismatch")
    end
end
assert(coro_steps == 3, "coroutine yield count mismatch")
assert(coro_sum == 115, "coroutine yield sum mismatch")

-- 4. String pattern matching (gmatch, gsub, match)
local raw_cfg = "arch=x86_64; abi=linux; pages=4096; rings=3"
local kv = {}
for k, v in string.gmatch(raw_cfg, "([%a_]+)=([%w_]+)") do
    kv[k] = v
end
assert(kv.arch == "x86_64" and kv.abi == "linux" and kv.pages == "4096" and kv.rings == "3",
    "string.gmatch parse mismatch")

local cleaned, nsub = string.gsub("wmos--lua--54", "%-%-", "_")
assert(cleaned == "wmos_lua_54" and nsub == 2, "string.gsub mismatch")

local major, minor = string.match(_VERSION, "Lua (%d+)%.(%d+)")
assert(tonumber(major) >= 5 and tonumber(minor) >= 4, "Lua 5.4+ version required")

-- 5. Lua 5.4 native 64-bit integer math and bitwise operators
local big = 0x123456789ABCDEF0
local mid = (big >> 16) & 0xFFFFFFFF
assert(math.type(big) == "integer" and math.type(mid) == "integer", "integer subtype mismatch")
assert(mid == 0x56789ABC, "64-bit shift/mask mismatch")
assert((1000000007 // 97) == 10309278, "integer floor division mismatch")
assert((1000000007 % 97) == 41, "integer modulo mismatch")
assert(((0xF0F0 ~ 0x0FF0) | 0x000F) == 0xFF0F, "bitwise xor/or mismatch")

-- 6. Table sorting with multi-key comparator
local items = {
    { name = "delta", prio = 3 },
    { name = "alpha", prio = 1 },
    { name = "gamma", prio = 2 },
    { name = "beta",  prio = 1 },
}
table.sort(items, function(x, y)
    if x.prio ~= y.prio then
        return x.prio < y.prio
    end
    return x.name < y.name
end)
local sorted_names = {}
for i = 1, #items do
    sorted_names[i] = items[i].name
end
assert(table.concat(sorted_names, ",") == "alpha,beta,gamma,delta", "table.sort order mismatch")

-- 7. Pure-Lua 5.4 SHA-256 checksum (verified against FIPS 180-4 test vector)
local SHA256_K = {
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
}

local function rotr32(x, n)
    return ((x >> n) | (x << (32 - n))) & 0xFFFFFFFF
end

local function sha256_hex(msg)
    local h = {
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    }
    local len = #msg
    local bit_len = len * 8
    local pad_zeros = (55 - len) % 64
    local tail = {}
    for shift = 56, 0, -8 do
        tail[#tail + 1] = string.char((bit_len >> shift) & 0xFF)
    end
    local padded = msg .. string.char(0x80) .. string.rep("\0", pad_zeros) .. table.concat(tail)
    assert((#padded % 64) == 0, "sha256 block alignment mismatch")

    local w = {}
    for blk = 1, #padded, 64 do
        for i = 1, 16 do
            local off = blk + (i - 1) * 4
            local b1, b2, b3, b4 = string.byte(padded, off, off + 3)
            w[i] = (b1 << 24) | (b2 << 16) | (b3 << 8) | b4
        end
        for i = 17, 64 do
            local s0 = rotr32(w[i - 15], 7) ~ rotr32(w[i - 15], 18) ~ (w[i - 15] >> 3)
            local s1 = rotr32(w[i - 2], 17) ~ rotr32(w[i - 2], 19) ~ (w[i - 2] >> 10)
            w[i] = (w[i - 16] + s0 + w[i - 7] + s1) & 0xFFFFFFFF
        end

        local a, b, c, d, e, f, g, hh = h[1], h[2], h[3], h[4], h[5], h[6], h[7], h[8]
        for i = 1, 64 do
            local S1 = rotr32(e, 6) ~ rotr32(e, 11) ~ rotr32(e, 25)
            local ch = (e & f) ~ ((~e & 0xFFFFFFFF) & g)
            local t1 = (hh + S1 + ch + SHA256_K[i] + w[i]) & 0xFFFFFFFF
            local S0 = rotr32(a, 2) ~ rotr32(a, 13) ~ rotr32(a, 22)
            local maj = (a & b) ~ (a & c) ~ (b & c)
            local t2 = (S0 + maj) & 0xFFFFFFFF

            hh = g
            g = f
            f = e
            e = (d + t1) & 0xFFFFFFFF
            d = c
            c = b
            b = a
            a = (t1 + t2) & 0xFFFFFFFF
        end

        h[1] = (h[1] + a) & 0xFFFFFFFF
        h[2] = (h[2] + b) & 0xFFFFFFFF
        h[3] = (h[3] + c) & 0xFFFFFFFF
        h[4] = (h[4] + d) & 0xFFFFFFFF
        h[5] = (h[5] + e) & 0xFFFFFFFF
        h[6] = (h[6] + f) & 0xFFFFFFFF
        h[7] = (h[7] + g) & 0xFFFFFFFF
        h[8] = (h[8] + hh) & 0xFFFFFFFF
    end

    return string.format(
        "%08x%08x%08x%08x%08x%08x%08x%08x",
        h[1], h[2], h[3], h[4], h[5], h[6], h[7], h[8]
    )
end

local digest_abc = sha256_hex("abc")
assert(
    digest_abc == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    "sha256('abc') digest mismatch: " .. digest_abc
)
assert(sha256_hex("wmos-lua54-oss") ~= digest_abc, "sha256 avalanche mismatch")

print(string.format("LUA54_OSS_PASS fib20=%d coro=%d meta=%d", fib20, coro_steps, meta_val))
