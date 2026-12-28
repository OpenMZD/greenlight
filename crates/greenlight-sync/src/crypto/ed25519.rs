//! Pure-Rust RFC 8032 Ed25519 field arithmetic (5x51-bit GF(2^255 - 19)), twisted Edwards group
//! operations, strict small-order/canonical validation, signing, and verification.

use super::sha::Sha512;
use super::{CryptoError, ct_eq_bytes, zeroize_bytes};

const MASK51: u64 = (1u64 << 51) - 1;

/// Field element in GF(2^255 - 19), stored as 5 limbs in radix 2^51.
#[derive(Copy, Clone)]
struct Fe([u64; 5]);

impl Fe {
    const ZERO: Self = Self([0, 0, 0, 0, 0]);
    const ONE: Self = Self([1, 0, 0, 0, 0]);

    fn from_u64(v: u64) -> Self {
        Self([v & MASK51, v >> 51, 0, 0, 0])
    }

    fn add(self, rhs: Self) -> Self {
        Self([
            self.0[0] + rhs.0[0],
            self.0[1] + rhs.0[1],
            self.0[2] + rhs.0[2],
            self.0[3] + rhs.0[3],
            self.0[4] + rhs.0[4],
        ])
        .reduce_weak()
    }

    fn sub(self, rhs: Self) -> Self {
        // Add 2*p to prevent underflow (limbs of rhs are < 2^52 after reduce_weak).
        const TWO_P: [u64; 5] = [
            0x000f_ffff_ffff_ffda,
            0x000f_ffff_ffff_fffe,
            0x000f_ffff_ffff_fffe,
            0x000f_ffff_ffff_fffe,
            0x000f_ffff_ffff_fffe,
        ];
        Self([
            self.0[0] + TWO_P[0] - rhs.0[0],
            self.0[1] + TWO_P[1] - rhs.0[1],
            self.0[2] + TWO_P[2] - rhs.0[2],
            self.0[3] + TWO_P[3] - rhs.0[3],
            self.0[4] + TWO_P[4] - rhs.0[4],
        ])
        .reduce_weak()
    }

    fn neg(self) -> Self {
        Self::ZERO.sub(self)
    }

    fn reduce_weak(self) -> Self {
        let mut h = self.0;
        let c0 = h[0] >> 51;
        h[0] &= MASK51;
        h[1] += c0;
        let c1 = h[1] >> 51;
        h[1] &= MASK51;
        h[2] += c1;
        let c2 = h[2] >> 51;
        h[2] &= MASK51;
        h[3] += c2;
        let c3 = h[3] >> 51;
        h[3] &= MASK51;
        h[4] += c3;
        let c4 = h[4] >> 51;
        h[4] &= MASK51;
        h[0] += c4 * 19;
        let c0b = h[0] >> 51;
        h[0] &= MASK51;
        h[1] += c0b;
        Self(h)
    }

    fn mul(self, rhs: Self) -> Self {
        let a = self.0;
        let b = rhs.0;

        let a0 = u128::from(a[0]);
        let a1 = u128::from(a[1]);
        let a2 = u128::from(a[2]);
        let a3 = u128::from(a[3]);
        let a4 = u128::from(a[4]);

        let b0 = u128::from(b[0]);
        let b1 = u128::from(b[1]);
        let b2 = u128::from(b[2]);
        let b3 = u128::from(b[3]);
        let b4 = u128::from(b[4]);

        let b1_19 = b1 * 19;
        let b2_19 = b2 * 19;
        let b3_19 = b3 * 19;
        let b4_19 = b4 * 19;

        let mut t0 = a0 * b0 + a1 * b4_19 + a2 * b3_19 + a3 * b2_19 + a4 * b1_19;
        let mut t1 = a0 * b1 + a1 * b0 + a2 * b4_19 + a3 * b3_19 + a4 * b2_19;
        let mut t2 = a0 * b2 + a1 * b1 + a2 * b0 + a3 * b4_19 + a4 * b3_19;
        let mut t3 = a0 * b3 + a1 * b2 + a2 * b1 + a3 * b0 + a4 * b4_19;
        let mut t4 = a0 * b4 + a1 * b3 + a2 * b2 + a3 * b1 + a4 * b0;

        let mask = u128::from(MASK51);
        t1 += t0 >> 51;
        t0 &= mask;
        t2 += t1 >> 51;
        t1 &= mask;
        t3 += t2 >> 51;
        t2 &= mask;
        t4 += t3 >> 51;
        t3 &= mask;
        t0 += (t4 >> 51) * 19;
        t4 &= mask;
        t1 += t0 >> 51;
        t0 &= mask;

        Self([t0 as u64, t1 as u64, t2 as u64, t3 as u64, t4 as u64])
    }

    fn sq(self) -> Self {
        self.mul(self)
    }

    fn pow_u256(self, exp: &[u8; 32]) -> Self {
        let mut res = Self::ONE;
        let mut base = self;
        for &byte in exp {
            for bit in 0..8 {
                if (byte >> bit) & 1 != 0 {
                    res = res.mul(base);
                }
                base = base.sq();
            }
        }
        res
    }

    /// Compute multiplicative inverse `self^(p - 2) mod p`.
    fn invert(self) -> Self {
        // p - 2 = 2^255 - 21 = 0x7fff...ffeb (little-endian)
        let mut exp = [0xffu8; 32];
        exp[0] = 0xeb;
        exp[31] = 0x7f;
        self.pow_u256(&exp)
    }

    /// Compute `self^((p - 5) / 8) = self^(2^252 - 3) mod p`.
    fn pow22523(self) -> Self {
        // 2^252 - 3 = 0x0fff...fffd (little-endian)
        let mut exp = [0xffu8; 32];
        exp[0] = 0xfd;
        exp[31] = 0x0f;
        self.pow_u256(&exp)
    }

    /// Canonical 32-byte little-endian encoding in `[0, p - 1]`.
    fn to_bytes(self) -> [u8; 32] {
        let mut h = self.reduce_weak().reduce_weak().0;

        // Constant-time conditional subtraction of p = [2^51-19, 2^51-1, 2^51-1, 2^51-1, 2^51-1]
        let mut q = (h[0] + 19) >> 51;
        q = (h[1] + q) >> 51;
        q = (h[2] + q) >> 51;
        q = (h[3] + q) >> 51;
        q = (h[4] + q) >> 51;

        h[0] += 19 * q;
        let c0 = h[0] >> 51;
        h[0] &= MASK51;
        h[1] += c0;
        let c1 = h[1] >> 51;
        h[1] &= MASK51;
        h[2] += c1;
        let c2 = h[2] >> 51;
        h[2] &= MASK51;
        h[3] += c2;
        let c3 = h[3] >> 51;
        h[3] &= MASK51;
        h[4] = (h[4] + c3) & MASK51;

        let mut out = [0u8; 32];
        let w0 = h[0] | (h[1] << 51);
        let w1 = (h[1] >> 13) | (h[2] << 38);
        let w2 = (h[2] >> 26) | (h[3] << 25);
        let w3 = (h[3] >> 39) | (h[4] << 12);
        out[0..8].copy_from_slice(&w0.to_le_bytes());
        out[8..16].copy_from_slice(&w1.to_le_bytes());
        out[16..24].copy_from_slice(&w2.to_le_bytes());
        out[24..32].copy_from_slice(&w3.to_le_bytes());
        out
    }

    /// Strictly decode 255-bit canonical coordinate `< p = 2^255 - 19` (caller clears sign bit).
    fn from_bytes_canonical(bytes: &[u8; 32]) -> Option<Self> {
        let w0 = u64::from_le_bytes(bytes[0..8].try_into().unwrap());
        let w1 = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
        let w2 = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
        let w3 = u64::from_le_bytes(bytes[24..32].try_into().unwrap());

        let h0 = w0 & MASK51;
        let h1 = ((w0 >> 51) | (w1 << 13)) & MASK51;
        let h2 = ((w1 >> 38) | (w2 << 26)) & MASK51;
        let h3 = ((w2 >> 25) | (w3 << 39)) & MASK51;
        let h4 = (w3 >> 12) & MASK51;

        // Reject non-canonical values >= 2^255 - 19
        if h4 == MASK51 && h3 == MASK51 && h2 == MASK51 && h1 == MASK51 && h0 >= (MASK51 - 18) {
            return None;
        }
        Some(Self([h0, h1, h2, h3, h4]))
    }

    fn eq_canonical(self, other: Self) -> bool {
        ct_eq_bytes(&self.to_bytes(), &other.to_bytes())
    }
}

fn edwards_d() -> Fe {
    // d = -121665 / 121666 mod p
    Fe::from_u64(121_665)
        .neg()
        .mul(Fe::from_u64(121_666).invert())
}

fn sqrt_minus_one() -> Fe {
    // sqrt(-1) = 2^((p - 1) / 4) = 2^(2^253 - 5) mod p
    let mut exp = [0xffu8; 32];
    exp[0] = 0xfb;
    exp[31] = 0x1f;
    Fe::from_u64(2).pow_u256(&exp)
}

/// Extended twisted Edwards point (X, Y, Z, T) where x=X/Z, y=Y/Z, xy=T/Z.
#[derive(Copy, Clone)]
struct EdwardsPoint {
    x: Fe,
    y: Fe,
    z: Fe,
    t: Fe,
}

impl EdwardsPoint {
    const IDENTITY: Self = Self {
        x: Fe::ZERO,
        y: Fe::ONE,
        z: Fe::ONE,
        t: Fe::ZERO,
    };

    fn basepoint() -> Self {
        // B_y = 4/5 mod p, B_x > 0 (even LSB per RFC 8032 §5.1)
        let mut enc = Fe::from_u64(4).mul(Fe::from_u64(5).invert()).to_bytes();
        enc[31] &= 0x7f; // sign bit = 0
        Self::decode(&enc).expect("RFC 8032 basepoint is always valid")
    }

    fn decode(bytes: &[u8; 32]) -> Option<Self> {
        let sign = (bytes[31] >> 7) & 1;
        let mut y_bytes = *bytes;
        y_bytes[31] &= 0x7f;
        let y = Fe::from_bytes_canonical(&y_bytes)?;

        // x^2 = (y^2 - 1) / (d * y^2 + 1) mod p
        let y2 = y.sq();
        let u = y2.sub(Fe::ONE);
        let v = edwards_d().mul(y2).add(Fe::ONE);
        let v3 = v.sq().mul(v);
        let v7 = v3.sq().mul(v);

        let mut x = u.mul(v3).mul(u.mul(v7).pow22523());
        let vx2 = v.mul(x.sq());
        if !vx2.eq_canonical(u) {
            if vx2.eq_canonical(u.neg()) {
                x = x.mul(sqrt_minus_one());
            } else {
                return None;
            }
        }

        let x_bytes = x.to_bytes();
        let is_zero = x_bytes.iter().all(|&b| b == 0);
        if is_zero && sign == 1 {
            return None;
        }
        if (x_bytes[0] & 1) != sign {
            x = x.neg();
        }

        Some(Self {
            x,
            y,
            z: Fe::ONE,
            t: x.mul(y),
        })
    }

    fn encode(self) -> [u8; 32] {
        let zinv = self.z.invert();
        let x = self.x.mul(zinv);
        let y = self.y.mul(zinv);
        let mut out = y.to_bytes();
        out[31] |= (x.to_bytes()[0] & 1) << 7;
        out
    }

    /// Complete unified addition on twisted Edwards curve with a = -1.
    fn add(self, rhs: Self, two_d: Fe) -> Self {
        let a = self.y.sub(self.x).mul(rhs.y.sub(rhs.x));
        let b = self.y.add(self.x).mul(rhs.y.add(rhs.x));
        let c = self.t.mul(two_d).mul(rhs.t);
        let d = self.z.add(self.z).mul(rhs.z);
        let e = b.sub(a);
        let f = d.sub(c);
        let g = d.add(c);
        let h = b.add(a);
        Self {
            x: e.mul(f),
            y: g.mul(h),
            t: e.mul(h),
            z: f.mul(g),
        }
    }

    /// Complete unified doubling on twisted Edwards curve with a = -1.
    fn double(self, two_d: Fe) -> Self {
        self.add(self, two_d)
    }

    /// Returns `true` iff `self` lies in the 8-torsion small-order subgroup (`[8]P == IDENTITY`).
    fn is_small_order(self, two_d: Fe) -> bool {
        let p2 = self.double(two_d);
        let p4 = p2.double(two_d);
        let p8 = p4.double(two_d);
        ct_eq_bytes(&p8.encode(), &Self::IDENTITY.encode())
    }

    fn scalar_mul(self, scalar: &[u8; 32]) -> Self {
        let d = edwards_d();
        let two_d = d.add(d);
        let mut acc = Self::IDENTITY;
        let mut cur = self;
        for &byte in scalar {
            for bit in 0..8 {
                if (byte >> bit) & 1 != 0 {
                    acc = acc.add(cur, two_d);
                }
                cur = cur.add(cur, two_d);
            }
        }
        acc
    }
}

/// Group order L = 2^252 + 27742317777372353535851937790883648493 (little-endian 4x u64).
const SCALAR_L: [u64; 4] = [
    0x5812_631a_5cf5_d3ed,
    0x14de_f9de_a2f7_9cd6,
    0x0000_0000_0000_0000,
    0x1000_0000_0000_0000,
];

fn u256_from_le(bytes: &[u8; 32]) -> [u64; 4] {
    [
        u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
        u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
        u64::from_le_bytes(bytes[16..24].try_into().unwrap()),
        u64::from_le_bytes(bytes[24..32].try_into().unwrap()),
    ]
}

fn u256_to_le(v: [u64; 4]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[0..8].copy_from_slice(&v[0].to_le_bytes());
    out[8..16].copy_from_slice(&v[1].to_le_bytes());
    out[16..24].copy_from_slice(&v[2].to_le_bytes());
    out[24..32].copy_from_slice(&v[3].to_le_bytes());
    out
}

fn u256_gte(a: [u64; 4], b: [u64; 4]) -> bool {
    for i in (0..4).rev() {
        if a[i] > b[i] {
            return true;
        }
        if a[i] < b[i] {
            return false;
        }
    }
    true
}

fn u256_sub(a: [u64; 4], b: [u64; 4]) -> [u64; 4] {
    let mut out = [0u64; 4];
    let mut borrow = 0u64;
    for i in 0..4 {
        let (d1, b1) = a[i].overflowing_sub(b[i]);
        let (d2, b2) = d1.overflowing_sub(borrow);
        out[i] = d2;
        borrow = u64::from(b1 || b2);
    }
    out
}

/// Exact big-integer reduction of a 512-bit little-endian integer modulo `SCALAR_L`.
fn scalar_reduce_u512(bytes: &[u8; 64]) -> [u8; 32] {
    let mut rem = [0u64; 4];
    for bit_idx in (0..512).rev() {
        let bit = u64::from((bytes[bit_idx / 8] >> (bit_idx % 8)) & 1);
        // rem = (rem << 1) | bit (since rem < L < 2^253, no carry out of bit 255)
        let mut carry = bit;
        for limb in &mut rem {
            let next_carry = *limb >> 63;
            *limb = (*limb << 1) | carry;
            carry = next_carry;
        }
        if u256_gte(rem, SCALAR_L) {
            rem = u256_sub(rem, SCALAR_L);
        }
    }
    u256_to_le(rem)
}

/// Compute `(r + k * a) mod L` using exact 512-bit product + reduction.
fn scalar_mul_add_mod_l(r: &[u8; 32], k: &[u8; 32], a: &[u8; 32]) -> [u8; 32] {
    let rv = u256_from_le(r);
    let kv = u256_from_le(k);
    let av = u256_from_le(a);

    let mut acc = [0u64; 8];
    acc[..4].copy_from_slice(&rv);

    for (i, &ki) in kv.iter().enumerate() {
        let mut carry = 0u128;
        for (j, &aj) in av.iter().enumerate() {
            let prod = u128::from(ki) * u128::from(aj) + u128::from(acc[i + j]) + carry;
            acc[i + j] = prod as u64;
            carry = prod >> 64;
        }
        let mut idx = i + 4;
        while carry > 0 && idx < 8 {
            let sum = u128::from(acc[idx]) + carry;
            acc[idx] = sum as u64;
            carry = sum >> 64;
            idx += 1;
        }
    }

    let mut wide = [0u8; 64];
    for (i, &limb) in acc.iter().enumerate() {
        wide[i * 8..i * 8 + 8].copy_from_slice(&limb.to_le_bytes());
    }
    scalar_reduce_u512(&wide)
}

fn clamp_secret(digest_lo: &[u8]) -> [u8; 32] {
    let mut a = [0u8; 32];
    a.copy_from_slice(&digest_lo[..32]);
    a[0] &= 248;
    a[31] &= 127;
    a[31] |= 64;
    a
}

pub(super) fn ed25519_public_from_seed(seed: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha512::hash_bytes(seed);
    let mut a = clamp_secret(&h[..32]);
    let pk = EdwardsPoint::basepoint().scalar_mul(&a).encode();
    zeroize_bytes(&mut h);
    zeroize_bytes(&mut a);
    pk
}

pub(super) fn ed25519_sign(seed: &[u8; 32], public: &[u8; 32], message: &[u8]) -> [u8; 64] {
    let mut h = Sha512::hash_bytes(seed);
    let mut a = clamp_secret(&h[..32]);

    let mut hr = Sha512::new();
    hr.update(&h[32..64]);
    hr.update(message);
    let mut r_wide = hr.finalize();
    let mut r = scalar_reduce_u512(&r_wide);
    let r_enc = EdwardsPoint::basepoint().scalar_mul(&r).encode();

    let mut hk = Sha512::new();
    hk.update(&r_enc);
    hk.update(public);
    hk.update(message);
    let k = scalar_reduce_u512(&hk.finalize());

    let s = scalar_mul_add_mod_l(&r, &k, &a);

    zeroize_bytes(&mut h);
    zeroize_bytes(&mut a);
    zeroize_bytes(&mut r_wide);
    zeroize_bytes(&mut r);

    let mut sig = [0u8; 64];
    sig[..32].copy_from_slice(&r_enc);
    sig[32..64].copy_from_slice(&s);
    sig
}

pub(super) fn ed25519_verify(
    public: &[u8; 32],
    message: &[u8],
    sig: &[u8; 64],
) -> Result<(), CryptoError> {
    let d = edwards_d();
    let two_d = d.add(d);

    let a_pt = EdwardsPoint::decode(public).ok_or(CryptoError::InvalidPublicKey)?;
    if a_pt.is_small_order(two_d) {
        return Err(CryptoError::InvalidPublicKey);
    }

    let mut r_bytes = [0u8; 32];
    r_bytes.copy_from_slice(&sig[..32]);
    let r_pt = EdwardsPoint::decode(&r_bytes).ok_or(CryptoError::InvalidSignatureEncoding)?;
    if r_pt.is_small_order(two_d) {
        return Err(CryptoError::InvalidSignatureEncoding);
    }

    let mut s_bytes = [0u8; 32];
    s_bytes.copy_from_slice(&sig[32..64]);
    if u256_gte(u256_from_le(&s_bytes), SCALAR_L) {
        return Err(CryptoError::NonCanonicalScalar);
    }

    let mut hk = Sha512::new();
    hk.update(&r_bytes);
    hk.update(public);
    hk.update(message);
    let k = scalar_reduce_u512(&hk.finalize());

    let lhs = EdwardsPoint::basepoint().scalar_mul(&s_bytes);
    let rhs = r_pt.add(a_pt.scalar_mul(&k), two_d);

    if ct_eq_bytes(&lhs.encode(), &rhs.encode()) {
        Ok(())
    } else {
        Err(CryptoError::SignatureMismatch)
    }
}
