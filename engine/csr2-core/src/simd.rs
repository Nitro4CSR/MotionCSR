//! Minimal explicit SIMD layer for the lane kernel.
//!
//! Every operation is an exact IEEE-754 binary32 operation (add, sub, mul, div, compare,
//! select, truncating conversion), so a vector computes, lane by lane, exactly what the scalar
//! kernel computes.  There are deliberately no fused multiply-add, reciprocal or square-root
//! approximations, min/max instructions (their NaN rules differ from Python's max/min) or
//! reassociation.
//!
//! Comparisons follow Rust's operators: `<`, `<=`, `>`, `>=`, `==` are ordered (false when
//! either operand is NaN) and `!=` is unordered-or-not-equal (true when either is NaN).
//!
//! Implementations: AVX2 (2 x 8 lanes), AVX-512F (1 x 16 or 2 x 16 lanes), SSE2 (4 x 4 lanes,
//! the x86-64 baseline), NEON (4 x 4 or 8 x 4 lanes, the AArch64 baseline) and a portable array
//! fallback (other architectures, or the `portable-lanes` feature for diagnostics).  Each build
//! compiles only its own architecture's implementations.

// Lane loops index the input and output arrays by the same lane number, like the lane macros
// and the intrinsics' lane order; iterator chains would hide that correspondence.
#![allow(clippy::needless_range_loop)]
#![allow(clippy::missing_safety_doc)]

/// A vector of `N` binary32 lanes with lane masks and 32-bit integer lanes.
///
/// # Safety
/// The methods may execute instructions of the implementation's instruction set; callers must
/// only use an implementation whose instruction set the CPU supports (runtime-dispatched).
pub trait LaneVec: Copy {
    const N: usize;
    type M: Copy;
    type I: Copy;
    unsafe fn splat(x: f32) -> Self;
    unsafe fn load(p: *const f32) -> Self;
    unsafe fn store(self, p: *mut f32);
    unsafe fn add(self, b: Self) -> Self;
    unsafe fn sub(self, b: Self) -> Self;
    unsafe fn mul(self, b: Self) -> Self;
    unsafe fn div(self, b: Self) -> Self;
    /// exact negation (sign flip, like Rust's unary `-`, NaN included)
    unsafe fn neg(self) -> Self;
    unsafe fn lt(self, b: Self) -> Self::M;
    unsafe fn le(self, b: Self) -> Self::M;
    unsafe fn gt(self, b: Self) -> Self::M;
    unsafe fn ge(self, b: Self) -> Self::M;
    unsafe fn eq(self, b: Self) -> Self::M;
    /// unordered or not equal (Rust `!=`)
    unsafe fn ne(self, b: Self) -> Self::M;
    /// m ? a : b per lane
    unsafe fn select(m: Self::M, a: Self, b: Self) -> Self;
    unsafe fn mand(a: Self::M, b: Self::M) -> Self::M;
    unsafe fn mor(a: Self::M, b: Self::M) -> Self::M;
    unsafe fn mnot(a: Self::M) -> Self::M;
    /// lane i -> bit i
    unsafe fn mbits(m: Self::M) -> u32;
    unsafe fn mfrom(bits: u32) -> Self::M;
    /// truncating f32 -> i32 (callers guarantee the range)
    unsafe fn cvtt(self) -> Self::I;
    /// i32 -> f32 (round to nearest; exact below 2^24)
    unsafe fn cvtf(i: Self::I) -> Self;
    unsafe fn istore(i: Self::I, p: *mut i32);
    /// lane k = *base.add(i[k]) (2026-09-29am).  A pure load: identical values to the scalar
    /// per-lane loop it replaces; ISAs with a hardware gather override it.  Callers guarantee
    /// every index is in bounds.
    #[inline(always)]
    unsafe fn gather(base: *const f32, i: Self::I) -> Self {
        unsafe {
            let mut idx = [0i32; 32];
            Self::istore(i, idx.as_mut_ptr());
            let mut v = [0.0f32; 32];
            for k in 0..Self::N {
                v[k] = *base.add(idx[k] as usize);
            }
            Self::load(v.as_ptr())
        }
    }
    /// (lane k of a, lane k of b) = (*pairs.add(2 i[k]), *pairs.add(2 i[k] + 1)) (2026-09-30ar):
    /// both samples of a curve segment from an interleaved table.  Pure loads (bit-identical to
    /// two `gather`s from the separate tables); ISAs with a 64-bit gather load each pair at once.
    #[inline(always)]
    unsafe fn gather_pair(pairs: *const f32, i: Self::I) -> (Self, Self) {
        unsafe {
            let mut idx = [0i32; 32];
            Self::istore(i, idx.as_mut_ptr());
            let mut a = [0.0f32; 32];
            let mut b = [0.0f32; 32];
            for k in 0..Self::N {
                a[k] = *pairs.add(2 * idx[k] as usize);
                b[k] = *pairs.add(2 * idx[k] as usize + 1);
            }
            (Self::load(a.as_ptr()), Self::load(b.as_ptr()))
        }
    }
}

// ------------------------------------------------------------------------------------------
// Portable fallback: plain arrays with all-ones lane masks, written so that LLVM vectorizes each
// operation for the target (SSE2 / NEON / ...).  Exact by construction: every lane is the plain
// binary32 operation, and select is a bitwise blend.

#[derive(Clone, Copy)]
pub struct Portable<const N: usize>(pub [f32; N]);

/// Lane mask: 0 (false) or -1 (all bits set) per lane.
#[derive(Clone, Copy)]
pub struct PMask<const N: usize>(pub [i32; N]);

macro_rules! port_bin {
    ($name:ident, $op:tt) => {
        #[inline(always)]
        unsafe fn $name(self, b: Self) -> Self {
            let mut o = [0.0f32; N];
            for i in 0..N {
                o[i] = self.0[i] $op b.0[i];
            }
            Portable(o)
        }
    };
}
macro_rules! port_cmp {
    ($name:ident, $op:tt) => {
        #[inline(always)]
        unsafe fn $name(self, b: Self) -> PMask<N> {
            let mut m = [0i32; N];
            for i in 0..N {
                m[i] = -((self.0[i] $op b.0[i]) as i32);
            }
            PMask(m)
        }
    };
}

impl<const N: usize> LaneVec for Portable<N> {
    const N: usize = N;
    type M = PMask<N>;
    type I = [i32; N];
    #[inline(always)]
    unsafe fn splat(x: f32) -> Self {
        Portable([x; N])
    }
    #[inline(always)]
    unsafe fn load(p: *const f32) -> Self {
        let mut o = [0.0f32; N];
        unsafe { std::ptr::copy_nonoverlapping(p, o.as_mut_ptr(), N) };
        Portable(o)
    }
    #[inline(always)]
    unsafe fn store(self, p: *mut f32) {
        unsafe { std::ptr::copy_nonoverlapping(self.0.as_ptr(), p, N) };
    }
    port_bin!(add, +);
    port_bin!(sub, -);
    port_bin!(mul, *);
    port_bin!(div, /);
    #[inline(always)]
    unsafe fn neg(self) -> Self {
        let mut o = [0.0f32; N];
        for i in 0..N {
            o[i] = -self.0[i];
        }
        Portable(o)
    }
    port_cmp!(lt, <);
    port_cmp!(le, <=);
    port_cmp!(gt, >);
    port_cmp!(ge, >=);
    port_cmp!(eq, ==);
    port_cmp!(ne, !=);
    #[inline(always)]
    unsafe fn select(m: PMask<N>, a: Self, b: Self) -> Self {
        let mut o = [0.0f32; N];
        for i in 0..N {
            let mm = m.0[i] as u32;
            o[i] = f32::from_bits((a.0[i].to_bits() & mm) | (b.0[i].to_bits() & !mm));
        }
        Portable(o)
    }
    #[inline(always)]
    unsafe fn mand(a: PMask<N>, b: PMask<N>) -> PMask<N> {
        let mut m = [0i32; N];
        for i in 0..N {
            m[i] = a.0[i] & b.0[i];
        }
        PMask(m)
    }
    #[inline(always)]
    unsafe fn mor(a: PMask<N>, b: PMask<N>) -> PMask<N> {
        let mut m = [0i32; N];
        for i in 0..N {
            m[i] = a.0[i] | b.0[i];
        }
        PMask(m)
    }
    #[inline(always)]
    unsafe fn mnot(a: PMask<N>) -> PMask<N> {
        let mut m = [0i32; N];
        for i in 0..N {
            m[i] = !a.0[i];
        }
        PMask(m)
    }
    #[inline(always)]
    unsafe fn mbits(m: PMask<N>) -> u32 {
        let mut b = 0u32;
        for i in 0..N {
            b |= ((m.0[i] as u32) >> 31) << i;
        }
        b
    }
    #[inline(always)]
    unsafe fn mfrom(bits: u32) -> PMask<N> {
        let mut m = [0i32; N];
        for i in 0..N {
            m[i] = -(((bits >> i) & 1) as i32);
        }
        PMask(m)
    }
    #[inline(always)]
    unsafe fn cvtt(self) -> [i32; N] {
        let mut o = [0i32; N];
        for i in 0..N {
            // callers guarantee 0 <= x <= n - 1, so the plain truncation is in range
            o[i] = unsafe { self.0[i].to_int_unchecked::<i32>() };
        }
        o
    }
    #[inline(always)]
    unsafe fn cvtf(i: [i32; N]) -> Self {
        let mut o = [0.0f32; N];
        for k in 0..N {
            o[k] = i[k] as f32;
        }
        Portable(o)
    }
    #[inline(always)]
    unsafe fn istore(i: [i32; N], p: *mut i32) {
        unsafe { std::ptr::copy_nonoverlapping(i.as_ptr(), p, N) };
    }
}

// ------------------------------------------------------------------------------------------
#[cfg(target_arch = "x86_64")]
pub use x86::*;

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::LaneVec;
    use std::arch::x86_64::*;

    // ---------------- AVX2: 16 lanes as two __m256 -------------------------------------------
    #[derive(Clone, Copy)]
    pub struct Avx2x2(pub [__m256; 2]);

    macro_rules! avx2_bin {
        ($name:ident, $f:ident) => {
            #[inline(always)]
            unsafe fn $name(self, b: Self) -> Self {
                unsafe { Avx2x2([$f(self.0[0], b.0[0]), $f(self.0[1], b.0[1])]) }
            }
        };
    }
    macro_rules! avx2_cmp {
        ($name:ident, $imm:ident) => {
            #[inline(always)]
            unsafe fn $name(self, b: Self) -> [__m256; 2] {
                unsafe {
                    [
                        _mm256_cmp_ps::<$imm>(self.0[0], b.0[0]),
                        _mm256_cmp_ps::<$imm>(self.0[1], b.0[1]),
                    ]
                }
            }
        };
    }

    impl LaneVec for Avx2x2 {
        const N: usize = 16;
        type M = [__m256; 2];
        type I = [__m256i; 2];
        #[inline(always)]
        unsafe fn splat(x: f32) -> Self {
            unsafe { Avx2x2([_mm256_set1_ps(x), _mm256_set1_ps(x)]) }
        }
        #[inline(always)]
        unsafe fn load(p: *const f32) -> Self {
            unsafe { Avx2x2([_mm256_loadu_ps(p), _mm256_loadu_ps(p.add(8))]) }
        }
        #[inline(always)]
        unsafe fn store(self, p: *mut f32) {
            unsafe {
                _mm256_storeu_ps(p, self.0[0]);
                _mm256_storeu_ps(p.add(8), self.0[1]);
            }
        }
        avx2_bin!(add, _mm256_add_ps);
        avx2_bin!(sub, _mm256_sub_ps);
        avx2_bin!(mul, _mm256_mul_ps);
        avx2_bin!(div, _mm256_div_ps);
        #[inline(always)]
        unsafe fn neg(self) -> Self {
            unsafe {
                let sign = _mm256_castsi256_ps(_mm256_set1_epi32(i32::MIN));
                Avx2x2([
                    _mm256_xor_ps(self.0[0], sign),
                    _mm256_xor_ps(self.0[1], sign),
                ])
            }
        }
        avx2_cmp!(lt, _CMP_LT_OQ);
        avx2_cmp!(le, _CMP_LE_OQ);
        avx2_cmp!(gt, _CMP_GT_OQ);
        avx2_cmp!(ge, _CMP_GE_OQ);
        avx2_cmp!(eq, _CMP_EQ_OQ);
        avx2_cmp!(ne, _CMP_NEQ_UQ);
        #[inline(always)]
        unsafe fn select(m: [__m256; 2], a: Self, b: Self) -> Self {
            unsafe {
                Avx2x2([
                    _mm256_blendv_ps(b.0[0], a.0[0], m[0]),
                    _mm256_blendv_ps(b.0[1], a.0[1], m[1]),
                ])
            }
        }
        #[inline(always)]
        unsafe fn mand(a: [__m256; 2], b: [__m256; 2]) -> [__m256; 2] {
            unsafe { [_mm256_and_ps(a[0], b[0]), _mm256_and_ps(a[1], b[1])] }
        }
        #[inline(always)]
        unsafe fn mor(a: [__m256; 2], b: [__m256; 2]) -> [__m256; 2] {
            unsafe { [_mm256_or_ps(a[0], b[0]), _mm256_or_ps(a[1], b[1])] }
        }
        #[inline(always)]
        unsafe fn mnot(a: [__m256; 2]) -> [__m256; 2] {
            unsafe {
                let ones = _mm256_castsi256_ps(_mm256_set1_epi32(-1));
                [_mm256_xor_ps(a[0], ones), _mm256_xor_ps(a[1], ones)]
            }
        }
        #[inline(always)]
        unsafe fn mbits(m: [__m256; 2]) -> u32 {
            unsafe { (_mm256_movemask_ps(m[0]) as u32) | ((_mm256_movemask_ps(m[1]) as u32) << 8) }
        }
        #[inline(always)]
        unsafe fn mfrom(bits: u32) -> [__m256; 2] {
            unsafe {
                let sel = _mm256_setr_epi32(1, 2, 4, 8, 16, 32, 64, 128);
                let lo = _mm256_and_si256(_mm256_set1_epi32((bits & 0xff) as i32), sel);
                let hi = _mm256_and_si256(_mm256_set1_epi32(((bits >> 8) & 0xff) as i32), sel);
                [
                    _mm256_castsi256_ps(_mm256_cmpeq_epi32(lo, sel)),
                    _mm256_castsi256_ps(_mm256_cmpeq_epi32(hi, sel)),
                ]
            }
        }
        #[inline(always)]
        unsafe fn cvtt(self) -> [__m256i; 2] {
            unsafe {
                [
                    _mm256_cvttps_epi32(self.0[0]),
                    _mm256_cvttps_epi32(self.0[1]),
                ]
            }
        }
        #[inline(always)]
        unsafe fn cvtf(i: [__m256i; 2]) -> Self {
            unsafe { Avx2x2([_mm256_cvtepi32_ps(i[0]), _mm256_cvtepi32_ps(i[1])]) }
        }
        #[inline(always)]
        unsafe fn istore(i: [__m256i; 2], p: *mut i32) {
            unsafe {
                _mm256_storeu_si256(p as *mut __m256i, i[0]);
                _mm256_storeu_si256(p.add(8) as *mut __m256i, i[1]);
            }
        }
        #[inline(always)]
        unsafe fn gather(base: *const f32, i: [__m256i; 2]) -> Self {
            unsafe {
                Avx2x2([
                    _mm256_i32gather_ps::<4>(base, i[0]),
                    _mm256_i32gather_ps::<4>(base, i[1]),
                ])
            }
        }
        #[inline(always)]
        unsafe fn gather_pair(pairs: *const f32, i: [__m256i; 2]) -> (Self, Self) {
            unsafe {
                let p = pairs as *const f64;
                let mut a = [_mm256_setzero_ps(); 2];
                let mut b = [_mm256_setzero_ps(); 2];
                for k in 0..2 {
                    // lanes 0-3 / 4-7: [a0 b0 a1 b1 | a2 b2 a3 b3], [a4 b4 a5 b5 | a6 b6 a7 b7]
                    let lo =
                        _mm256_castpd_ps(_mm256_i32gather_pd::<8>(p, _mm256_castsi256_si128(i[k])));
                    let hi = _mm256_castpd_ps(_mm256_i32gather_pd::<8>(
                        p,
                        _mm256_extracti128_si256::<1>(i[k]),
                    ));
                    // [a0 a1 a4 a5 | a2 a3 a6 a7] -> [a0 a1 a2 a3 | a4 a5 a6 a7]
                    let ea = _mm256_shuffle_ps::<0b10_00_10_00>(lo, hi);
                    let eb = _mm256_shuffle_ps::<0b11_01_11_01>(lo, hi);
                    a[k] = _mm256_castpd_ps(_mm256_permute4x64_pd::<0b11_01_10_00>(
                        _mm256_castps_pd(ea),
                    ));
                    b[k] = _mm256_castpd_ps(_mm256_permute4x64_pd::<0b11_01_10_00>(
                        _mm256_castps_pd(eb),
                    ));
                }
                (Avx2x2(a), Avx2x2(b))
            }
        }
    }

    // ---------------- AVX2: 8 lanes as one __m256 (2026-10-01aw) ---------------------------
    // For small batches and the tail of compacted batches (same per-lane operations as Avx2x2).
    #[derive(Clone, Copy)]
    pub struct Avx2x1(pub __m256);

    impl LaneVec for Avx2x1 {
        const N: usize = 8;
        type M = __m256;
        type I = __m256i;
        #[inline(always)]
        unsafe fn splat(x: f32) -> Self {
            unsafe { Avx2x1(_mm256_set1_ps(x)) }
        }
        #[inline(always)]
        unsafe fn load(p: *const f32) -> Self {
            unsafe { Avx2x1(_mm256_loadu_ps(p)) }
        }
        #[inline(always)]
        unsafe fn store(self, p: *mut f32) {
            unsafe { _mm256_storeu_ps(p, self.0) }
        }
        #[inline(always)]
        unsafe fn add(self, b: Self) -> Self {
            unsafe { Avx2x1(_mm256_add_ps(self.0, b.0)) }
        }
        #[inline(always)]
        unsafe fn sub(self, b: Self) -> Self {
            unsafe { Avx2x1(_mm256_sub_ps(self.0, b.0)) }
        }
        #[inline(always)]
        unsafe fn mul(self, b: Self) -> Self {
            unsafe { Avx2x1(_mm256_mul_ps(self.0, b.0)) }
        }
        #[inline(always)]
        unsafe fn div(self, b: Self) -> Self {
            unsafe { Avx2x1(_mm256_div_ps(self.0, b.0)) }
        }
        #[inline(always)]
        unsafe fn neg(self) -> Self {
            unsafe {
                Avx2x1(_mm256_xor_ps(
                    self.0,
                    _mm256_castsi256_ps(_mm256_set1_epi32(i32::MIN)),
                ))
            }
        }
        #[inline(always)]
        unsafe fn lt(self, b: Self) -> __m256 {
            unsafe { _mm256_cmp_ps::<_CMP_LT_OQ>(self.0, b.0) }
        }
        #[inline(always)]
        unsafe fn le(self, b: Self) -> __m256 {
            unsafe { _mm256_cmp_ps::<_CMP_LE_OQ>(self.0, b.0) }
        }
        #[inline(always)]
        unsafe fn gt(self, b: Self) -> __m256 {
            unsafe { _mm256_cmp_ps::<_CMP_GT_OQ>(self.0, b.0) }
        }
        #[inline(always)]
        unsafe fn ge(self, b: Self) -> __m256 {
            unsafe { _mm256_cmp_ps::<_CMP_GE_OQ>(self.0, b.0) }
        }
        #[inline(always)]
        unsafe fn eq(self, b: Self) -> __m256 {
            unsafe { _mm256_cmp_ps::<_CMP_EQ_OQ>(self.0, b.0) }
        }
        #[inline(always)]
        unsafe fn ne(self, b: Self) -> __m256 {
            unsafe { _mm256_cmp_ps::<_CMP_NEQ_UQ>(self.0, b.0) }
        }
        #[inline(always)]
        unsafe fn select(m: __m256, a: Self, b: Self) -> Self {
            unsafe { Avx2x1(_mm256_blendv_ps(b.0, a.0, m)) }
        }
        #[inline(always)]
        unsafe fn mand(a: __m256, b: __m256) -> __m256 {
            unsafe { _mm256_and_ps(a, b) }
        }
        #[inline(always)]
        unsafe fn mor(a: __m256, b: __m256) -> __m256 {
            unsafe { _mm256_or_ps(a, b) }
        }
        #[inline(always)]
        unsafe fn mnot(a: __m256) -> __m256 {
            unsafe { _mm256_xor_ps(a, _mm256_castsi256_ps(_mm256_set1_epi32(-1))) }
        }
        #[inline(always)]
        unsafe fn mbits(m: __m256) -> u32 {
            unsafe { _mm256_movemask_ps(m) as u32 }
        }
        #[inline(always)]
        unsafe fn mfrom(bits: u32) -> __m256 {
            unsafe {
                let sel = _mm256_setr_epi32(1, 2, 4, 8, 16, 32, 64, 128);
                let v = _mm256_and_si256(_mm256_set1_epi32((bits & 0xff) as i32), sel);
                _mm256_castsi256_ps(_mm256_cmpeq_epi32(v, sel))
            }
        }
        #[inline(always)]
        unsafe fn cvtt(self) -> __m256i {
            unsafe { _mm256_cvttps_epi32(self.0) }
        }
        #[inline(always)]
        unsafe fn cvtf(i: __m256i) -> Self {
            unsafe { Avx2x1(_mm256_cvtepi32_ps(i)) }
        }
        #[inline(always)]
        unsafe fn istore(i: __m256i, p: *mut i32) {
            unsafe { _mm256_storeu_si256(p as *mut __m256i, i) }
        }
        #[inline(always)]
        unsafe fn gather(base: *const f32, i: __m256i) -> Self {
            unsafe { Avx2x1(_mm256_i32gather_ps::<4>(base, i)) }
        }
        #[inline(always)]
        unsafe fn gather_pair(pairs: *const f32, i: __m256i) -> (Self, Self) {
            unsafe {
                let p = pairs as *const f64;
                let lo = _mm256_castpd_ps(_mm256_i32gather_pd::<8>(p, _mm256_castsi256_si128(i)));
                let hi = _mm256_castpd_ps(_mm256_i32gather_pd::<8>(
                    p,
                    _mm256_extracti128_si256::<1>(i),
                ));
                let ea = _mm256_shuffle_ps::<0b10_00_10_00>(lo, hi);
                let eb = _mm256_shuffle_ps::<0b11_01_11_01>(lo, hi);
                let a =
                    _mm256_castpd_ps(_mm256_permute4x64_pd::<0b11_01_10_00>(_mm256_castps_pd(ea)));
                let b =
                    _mm256_castpd_ps(_mm256_permute4x64_pd::<0b11_01_10_00>(_mm256_castps_pd(eb)));
                (Avx2x1(a), Avx2x1(b))
            }
        }
    }

    // ---------------- AVX-512F: K x 16 lanes, native bit masks ------------------------------
    #[derive(Clone, Copy)]
    pub struct Avx512<const K: usize>(pub [__m512; K]);

    macro_rules! z_bin {
        ($name:ident, $f:ident) => {
            #[inline(always)]
            unsafe fn $name(self, b: Self) -> Self {
                let mut o = self.0;
                for k in 0..K {
                    o[k] = unsafe { $f(self.0[k], b.0[k]) };
                }
                Avx512(o)
            }
        };
    }
    macro_rules! z_cmp {
        ($name:ident, $imm:ident) => {
            #[inline(always)]
            unsafe fn $name(self, b: Self) -> u32 {
                let mut m = 0u32;
                for k in 0..K {
                    m |= (unsafe { _mm512_cmp_ps_mask::<$imm>(self.0[k], b.0[k]) } as u32)
                        << (16 * k);
                }
                m
            }
        };
    }

    impl<const K: usize> LaneVec for Avx512<K> {
        const N: usize = 16 * K;
        type M = u32;
        type I = [__m512i; K];
        #[inline(always)]
        unsafe fn splat(x: f32) -> Self {
            unsafe { Avx512([_mm512_set1_ps(x); K]) }
        }
        #[inline(always)]
        unsafe fn load(p: *const f32) -> Self {
            let mut o = unsafe { [_mm512_setzero_ps(); K] };
            for k in 0..K {
                o[k] = unsafe { _mm512_loadu_ps(p.add(16 * k)) };
            }
            Avx512(o)
        }
        #[inline(always)]
        unsafe fn store(self, p: *mut f32) {
            for k in 0..K {
                unsafe { _mm512_storeu_ps(p.add(16 * k), self.0[k]) };
            }
        }
        z_bin!(add, _mm512_add_ps);
        z_bin!(sub, _mm512_sub_ps);
        z_bin!(mul, _mm512_mul_ps);
        z_bin!(div, _mm512_div_ps);
        #[inline(always)]
        unsafe fn neg(self) -> Self {
            let mut o = self.0;
            for k in 0..K {
                o[k] = unsafe {
                    _mm512_castsi512_ps(_mm512_xor_si512(
                        _mm512_castps_si512(self.0[k]),
                        _mm512_set1_epi32(i32::MIN),
                    ))
                };
            }
            Avx512(o)
        }
        z_cmp!(lt, _CMP_LT_OQ);
        z_cmp!(le, _CMP_LE_OQ);
        z_cmp!(gt, _CMP_GT_OQ);
        z_cmp!(ge, _CMP_GE_OQ);
        z_cmp!(eq, _CMP_EQ_OQ);
        z_cmp!(ne, _CMP_NEQ_UQ);
        #[inline(always)]
        unsafe fn select(m: u32, a: Self, b: Self) -> Self {
            let mut o = a.0;
            for k in 0..K {
                o[k] = unsafe {
                    _mm512_mask_blend_ps(((m >> (16 * k)) & 0xffff) as __mmask16, b.0[k], a.0[k])
                };
            }
            Avx512(o)
        }
        #[inline(always)]
        unsafe fn mand(a: u32, b: u32) -> u32 {
            a & b
        }
        #[inline(always)]
        unsafe fn mor(a: u32, b: u32) -> u32 {
            a | b
        }
        #[inline(always)]
        unsafe fn mnot(a: u32) -> u32 {
            !a & (if K >= 2 { u32::MAX } else { 0xffff })
        }
        #[inline(always)]
        unsafe fn mbits(m: u32) -> u32 {
            m
        }
        #[inline(always)]
        unsafe fn mfrom(bits: u32) -> u32 {
            bits
        }
        #[inline(always)]
        unsafe fn cvtt(self) -> [__m512i; K] {
            let mut o = unsafe { [_mm512_setzero_si512(); K] };
            for k in 0..K {
                o[k] = unsafe { _mm512_cvttps_epi32(self.0[k]) };
            }
            o
        }
        #[inline(always)]
        unsafe fn cvtf(i: [__m512i; K]) -> Self {
            let mut o = unsafe { [_mm512_setzero_ps(); K] };
            for k in 0..K {
                o[k] = unsafe { _mm512_cvtepi32_ps(i[k]) };
            }
            Avx512(o)
        }
        #[inline(always)]
        unsafe fn istore(i: [__m512i; K], p: *mut i32) {
            for k in 0..K {
                unsafe { _mm512_storeu_si512(p.add(16 * k) as *mut __m512i, i[k]) };
            }
        }
        #[inline(always)]
        unsafe fn gather(base: *const f32, i: [__m512i; K]) -> Self {
            let mut o = unsafe { [_mm512_setzero_ps(); K] };
            for k in 0..K {
                o[k] = unsafe { _mm512_i32gather_ps::<4>(i[k], base) };
            }
            Avx512(o)
        }
        #[inline(always)]
        unsafe fn gather_pair(pairs: *const f32, i: [__m512i; K]) -> (Self, Self) {
            unsafe {
                let p = pairs as *const f64;
                let even =
                    _mm512_setr_epi32(0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30);
                let odd =
                    _mm512_setr_epi32(1, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23, 25, 27, 29, 31);
                let mut a = [_mm512_setzero_ps(); K];
                let mut b = [_mm512_setzero_ps(); K];
                for k in 0..K {
                    // lanes 0-7 / 8-15 as (a, b) pairs
                    let lo =
                        _mm512_castpd_ps(_mm512_i32gather_pd::<8>(_mm512_castsi512_si256(i[k]), p));
                    let hi = _mm512_castpd_ps(_mm512_i32gather_pd::<8>(
                        _mm512_extracti64x4_epi64::<1>(i[k]),
                        p,
                    ));
                    a[k] = _mm512_permutex2var_ps(lo, even, hi);
                    b[k] = _mm512_permutex2var_ps(lo, odd, hi);
                }
                (Avx512(a), Avx512(b))
            }
        }
    }

    // ---------------- SSE2 (x86-64 baseline): 16 lanes as four __m128 -----------------------
    #[derive(Clone, Copy)]
    pub struct Sse2x4(pub [__m128; 4]);

    macro_rules! sse_bin {
        ($name:ident, $f:ident) => {
            #[inline(always)]
            unsafe fn $name(self, b: Self) -> Self {
                let a = self.0;
                let b = b.0;
                unsafe {
                    Sse2x4([
                        $f(a[0], b[0]),
                        $f(a[1], b[1]),
                        $f(a[2], b[2]),
                        $f(a[3], b[3]),
                    ])
                }
            }
        };
    }
    macro_rules! sse_cmp {
        ($name:ident, $f:ident) => {
            #[inline(always)]
            unsafe fn $name(self, b: Self) -> [__m128; 4] {
                let a = self.0;
                let b = b.0;
                unsafe {
                    [
                        $f(a[0], b[0]),
                        $f(a[1], b[1]),
                        $f(a[2], b[2]),
                        $f(a[3], b[3]),
                    ]
                }
            }
        };
    }

    impl LaneVec for Sse2x4 {
        const N: usize = 16;
        type M = [__m128; 4];
        type I = [__m128i; 4];
        #[inline(always)]
        unsafe fn splat(x: f32) -> Self {
            unsafe { Sse2x4([_mm_set1_ps(x); 4]) }
        }
        #[inline(always)]
        unsafe fn load(p: *const f32) -> Self {
            unsafe {
                Sse2x4([
                    _mm_loadu_ps(p),
                    _mm_loadu_ps(p.add(4)),
                    _mm_loadu_ps(p.add(8)),
                    _mm_loadu_ps(p.add(12)),
                ])
            }
        }
        #[inline(always)]
        unsafe fn store(self, p: *mut f32) {
            for k in 0..4 {
                unsafe { _mm_storeu_ps(p.add(4 * k), self.0[k]) };
            }
        }
        sse_bin!(add, _mm_add_ps);
        sse_bin!(sub, _mm_sub_ps);
        sse_bin!(mul, _mm_mul_ps);
        sse_bin!(div, _mm_div_ps);
        #[inline(always)]
        unsafe fn neg(self) -> Self {
            let mut o = self.0;
            for k in 0..4 {
                o[k] = unsafe { _mm_xor_ps(self.0[k], _mm_castsi128_ps(_mm_set1_epi32(i32::MIN))) };
            }
            Sse2x4(o)
        }
        // _mm_cmp{lt,le,gt,ge,eq}_ps are ordered, _mm_cmpneq_ps is unordered-or-not-equal
        sse_cmp!(lt, _mm_cmplt_ps);
        sse_cmp!(le, _mm_cmple_ps);
        sse_cmp!(gt, _mm_cmpgt_ps);
        sse_cmp!(ge, _mm_cmpge_ps);
        sse_cmp!(eq, _mm_cmpeq_ps);
        sse_cmp!(ne, _mm_cmpneq_ps);
        #[inline(always)]
        unsafe fn select(m: [__m128; 4], a: Self, b: Self) -> Self {
            let mut o = a.0;
            for k in 0..4 {
                o[k] = unsafe { _mm_or_ps(_mm_and_ps(m[k], a.0[k]), _mm_andnot_ps(m[k], b.0[k])) };
            }
            Sse2x4(o)
        }
        #[inline(always)]
        unsafe fn mand(a: [__m128; 4], b: [__m128; 4]) -> [__m128; 4] {
            unsafe {
                [
                    _mm_and_ps(a[0], b[0]),
                    _mm_and_ps(a[1], b[1]),
                    _mm_and_ps(a[2], b[2]),
                    _mm_and_ps(a[3], b[3]),
                ]
            }
        }
        #[inline(always)]
        unsafe fn mor(a: [__m128; 4], b: [__m128; 4]) -> [__m128; 4] {
            unsafe {
                [
                    _mm_or_ps(a[0], b[0]),
                    _mm_or_ps(a[1], b[1]),
                    _mm_or_ps(a[2], b[2]),
                    _mm_or_ps(a[3], b[3]),
                ]
            }
        }
        #[inline(always)]
        unsafe fn mnot(a: [__m128; 4]) -> [__m128; 4] {
            unsafe {
                let ones = _mm_castsi128_ps(_mm_set1_epi32(-1));
                [
                    _mm_xor_ps(a[0], ones),
                    _mm_xor_ps(a[1], ones),
                    _mm_xor_ps(a[2], ones),
                    _mm_xor_ps(a[3], ones),
                ]
            }
        }
        #[inline(always)]
        unsafe fn mbits(m: [__m128; 4]) -> u32 {
            let mut r = 0u32;
            for k in 0..4 {
                r |= (unsafe { _mm_movemask_ps(m[k]) } as u32) << (4 * k);
            }
            r
        }
        #[inline(always)]
        unsafe fn mfrom(bits: u32) -> [__m128; 4] {
            unsafe {
                let sel = _mm_setr_epi32(1, 2, 4, 8);
                let mut o = [_mm_setzero_ps(); 4];
                for k in 0..4 {
                    let b = _mm_and_si128(_mm_set1_epi32(((bits >> (4 * k)) & 0xf) as i32), sel);
                    o[k] = _mm_castsi128_ps(_mm_cmpeq_epi32(b, sel));
                }
                o
            }
        }
        #[inline(always)]
        unsafe fn cvtt(self) -> [__m128i; 4] {
            let a = self.0;
            unsafe {
                [
                    _mm_cvttps_epi32(a[0]),
                    _mm_cvttps_epi32(a[1]),
                    _mm_cvttps_epi32(a[2]),
                    _mm_cvttps_epi32(a[3]),
                ]
            }
        }
        #[inline(always)]
        unsafe fn cvtf(i: [__m128i; 4]) -> Self {
            unsafe {
                Sse2x4([
                    _mm_cvtepi32_ps(i[0]),
                    _mm_cvtepi32_ps(i[1]),
                    _mm_cvtepi32_ps(i[2]),
                    _mm_cvtepi32_ps(i[3]),
                ])
            }
        }
        #[inline(always)]
        unsafe fn istore(i: [__m128i; 4], p: *mut i32) {
            for k in 0..4 {
                unsafe { _mm_storeu_si128(p.add(4 * k) as *mut __m128i, i[k]) };
            }
        }
    }
}

// ------------------------------------------------------------------------------------------
#[cfg(target_arch = "aarch64")]
pub use neon::*;

/// AArch64 Advanced SIMD (NEON), part of the ARMv8-A baseline, so it needs no runtime check.
/// `Neon<K>` holds `4 K` lanes as `K` float32x4_t.  FADD/FSUB/FMUL/FDIV/FNEG are the exact
/// binary32 operations (no FMLA/FMLS), FCMGT/FCMGE/FCMEQ are ordered and `!=` is NOT FCMEQ
/// (true when either operand is NaN), BSL is a bitwise blend, FCVTZS truncates toward zero and
/// SCVTF rounds to nearest (the FPCR default, the same mode the scalar code runs under).
#[cfg(target_arch = "aarch64")]
mod neon {
    use super::LaneVec;
    use core::arch::aarch64::*;

    #[derive(Clone, Copy)]
    pub struct Neon<const K: usize>(pub [float32x4_t; K]);

    /// lane weights of one quarter mask: lane j -> bit j
    const W: [u32; 4] = [1, 2, 4, 8];

    macro_rules! neon_bin {
        ($name:ident, $f:ident) => {
            #[inline(always)]
            unsafe fn $name(self, b: Self) -> Self {
                unsafe {
                    let mut o = self.0;
                    for k in 0..K {
                        o[k] = $f(self.0[k], b.0[k]);
                    }
                    Neon(o)
                }
            }
        };
    }
    macro_rules! neon_cmp {
        ($name:ident, $f:ident) => {
            #[inline(always)]
            unsafe fn $name(self, b: Self) -> [uint32x4_t; K] {
                unsafe {
                    let mut m = [vdupq_n_u32(0); K];
                    for k in 0..K {
                        m[k] = $f(self.0[k], b.0[k]);
                    }
                    m
                }
            }
        };
    }
    macro_rules! neon_mask {
        ($name:ident, $f:ident) => {
            #[inline(always)]
            unsafe fn $name(a: [uint32x4_t; K], b: [uint32x4_t; K]) -> [uint32x4_t; K] {
                unsafe {
                    let mut m = a;
                    for k in 0..K {
                        m[k] = $f(a[k], b[k]);
                    }
                    m
                }
            }
        };
    }

    impl<const K: usize> LaneVec for Neon<K> {
        const N: usize = 4 * K;
        type M = [uint32x4_t; K];
        type I = [int32x4_t; K];
        #[inline(always)]
        unsafe fn splat(x: f32) -> Self {
            unsafe { Neon([vdupq_n_f32(x); K]) }
        }
        #[inline(always)]
        unsafe fn load(p: *const f32) -> Self {
            unsafe {
                let mut o = [vdupq_n_f32(0.0); K];
                for k in 0..K {
                    o[k] = vld1q_f32(p.add(4 * k));
                }
                Neon(o)
            }
        }
        #[inline(always)]
        unsafe fn store(self, p: *mut f32) {
            unsafe {
                for k in 0..K {
                    vst1q_f32(p.add(4 * k), self.0[k]);
                }
            }
        }
        neon_bin!(add, vaddq_f32);
        neon_bin!(sub, vsubq_f32);
        neon_bin!(mul, vmulq_f32);
        neon_bin!(div, vdivq_f32);
        #[inline(always)]
        unsafe fn neg(self) -> Self {
            unsafe {
                let mut o = self.0;
                for k in 0..K {
                    o[k] = vnegq_f32(self.0[k]);
                }
                Neon(o)
            }
        }
        neon_cmp!(lt, vcltq_f32);
        neon_cmp!(le, vcleq_f32);
        neon_cmp!(gt, vcgtq_f32);
        neon_cmp!(ge, vcgeq_f32);
        neon_cmp!(eq, vceqq_f32);
        #[inline(always)]
        unsafe fn ne(self, b: Self) -> [uint32x4_t; K] {
            unsafe {
                let mut m = [vdupq_n_u32(0); K];
                for k in 0..K {
                    m[k] = vmvnq_u32(vceqq_f32(self.0[k], b.0[k]));
                }
                m
            }
        }
        #[inline(always)]
        unsafe fn select(m: [uint32x4_t; K], a: Self, b: Self) -> Self {
            unsafe {
                let mut o = a.0;
                for k in 0..K {
                    o[k] = vbslq_f32(m[k], a.0[k], b.0[k]);
                }
                Neon(o)
            }
        }
        neon_mask!(mand, vandq_u32);
        neon_mask!(mor, vorrq_u32);
        #[inline(always)]
        unsafe fn mnot(a: [uint32x4_t; K]) -> [uint32x4_t; K] {
            unsafe {
                let mut m = a;
                for k in 0..K {
                    m[k] = vmvnq_u32(a[k]);
                }
                m
            }
        }
        #[inline(always)]
        unsafe fn mbits(m: [uint32x4_t; K]) -> u32 {
            unsafe {
                // masks are 0 or all ones, so AND with the lane weights + add-across = movemask
                let w = vld1q_u32(W.as_ptr());
                let mut r = 0u32;
                for k in 0..K {
                    r |= vaddvq_u32(vandq_u32(m[k], w)) << (4 * k);
                }
                r
            }
        }
        #[inline(always)]
        unsafe fn mfrom(bits: u32) -> [uint32x4_t; K] {
            unsafe {
                let w = vld1q_u32(W.as_ptr());
                let mut m = [vdupq_n_u32(0); K];
                for k in 0..K {
                    m[k] = vtstq_u32(vdupq_n_u32((bits >> (4 * k)) & 0xf), w);
                }
                m
            }
        }
        #[inline(always)]
        unsafe fn cvtt(self) -> [int32x4_t; K] {
            unsafe {
                let mut o = [vdupq_n_s32(0); K];
                for k in 0..K {
                    o[k] = vcvtq_s32_f32(self.0[k]);
                }
                o
            }
        }
        #[inline(always)]
        unsafe fn cvtf(i: [int32x4_t; K]) -> Self {
            unsafe {
                let mut o = [vdupq_n_f32(0.0); K];
                for k in 0..K {
                    o[k] = vcvtq_f32_s32(i[k]);
                }
                Neon(o)
            }
        }
        #[inline(always)]
        unsafe fn istore(i: [int32x4_t; K], p: *mut i32) {
            unsafe {
                for k in 0..K {
                    vst1q_s32(p.add(4 * k), i[k]);
                }
            }
        }
        /// One 64-bit load per lane (the pair v[i], v[i + 1]) straight from the index register,
        /// de-interleaved with UZP1/UZP2: the same loaded values as the per-lane default,
        /// without the round trip of the indices and samples through the stack (2026-11-20).
        #[inline(always)]
        unsafe fn gather_pair(pairs: *const f32, i: [int32x4_t; K]) -> (Self, Self) {
            unsafe {
                let mut a = [vdupq_n_f32(0.0); K];
                let mut b = [vdupq_n_f32(0.0); K];
                for k in 0..K {
                    let ix = i[k];
                    let p0 = vld1_f32(pairs.add(2 * vgetq_lane_s32::<0>(ix) as usize));
                    let p1 = vld1_f32(pairs.add(2 * vgetq_lane_s32::<1>(ix) as usize));
                    let p2 = vld1_f32(pairs.add(2 * vgetq_lane_s32::<2>(ix) as usize));
                    let p3 = vld1_f32(pairs.add(2 * vgetq_lane_s32::<3>(ix) as usize));
                    let lo = vcombine_f32(p0, p1); // a0 b0 a1 b1
                    let hi = vcombine_f32(p2, p3); // a2 b2 a3 b3
                    a[k] = vuzp1q_f32(lo, hi);
                    b[k] = vuzp2q_f32(lo, hi);
                }
                (Neon(a), Neon(b))
            }
        }
    }
}
