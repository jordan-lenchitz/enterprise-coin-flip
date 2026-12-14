use rand::Rng;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::marker::PhantomData;
use std::ops::{Add, Mul, Sub};

/// A complex probability amplitude `re + im·i` in `ℂ`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Complex {
    pub re: f64,
    pub im: f64,
}

impl Complex {
    pub const ZERO: Self = Self { re: 0.0, im: 0.0 };
    pub const ONE: Self = Self { re: 1.0, im: 0.0 };

    #[inline]
    #[must_use]
    pub const fn new(re: f64, im: f64) -> Self {
        Complex { re, im }
    }

    /// Returns the squared magnitude `re² + im²` of this complex amplitude.
    ///
    /// ```
    /// use enterprise_coin_flip::quantum_simulator::Complex;
    ///
    /// let c = Complex::new(3.0, 4.0);
    /// assert_eq!(c.mag_sq(), 25.0);
    /// ```
    #[inline]
    #[must_use]
    pub const fn mag_sq(self) -> f64 {
        self.re * self.re + self.im * self.im
    }
}

impl Add for Complex {
    type Output = Self;

    #[inline]
    fn add(self, rhs: Self) -> Self::Output {
        Self::new(self.re + rhs.re, self.im + rhs.im)
    }
}

impl Sub for Complex {
    type Output = Self;

    #[inline]
    fn sub(self, rhs: Self) -> Self::Output {
        Self::new(self.re - rhs.re, self.im - rhs.im)
    }
}

impl Mul<f64> for Complex {
    type Output = Self;

    #[inline]
    fn mul(self, rhs: f64) -> Self::Output {
        Self::new(self.re * rhs, self.im * rhs)
    }
}

/// Classical outcome after collapsing a single qubit in the computational basis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CoinOutcome {
    Heads,
    Tails,
}

impl CoinOutcome {
    #[inline]
    #[must_use]
    pub const fn from_bit(bit: u8) -> Self {
        if bit == 1 { Self::Heads } else { Self::Tails }
    }

    #[inline]
    #[must_use]
    pub const fn as_bit(self) -> u8 {
        match self {
            Self::Tails => 0,
            Self::Heads => 1,
        }
    }

    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Heads => "HEADS",
            Self::Tails => "TAILS",
        }
    }
}

impl fmt::Display for CoinOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::Ground {}
    impl Sealed for super::Superposition {}
}

/// Sealed typestate marker trait for [`Qubit`] lifecycle phases.
pub trait QubitState: sealed::Sealed {}

/// Initial computational basis state `|0⟩` prior to Hadamard superposition.
#[derive(Debug)]
pub struct Ground;

/// Equal superposition state `|+⟩ = (|0⟩ + |1⟩) / √2`, ready for wave-function collapse.
#[derive(Debug)]
pub struct Superposition;

impl QubitState for Ground {}
impl QubitState for Superposition {}

/// Affine typestate qubit that enforces two laws of quantum mechanics at compile time:
///
/// 1. **No-Cloning Theorem**: `Qubit` intentionally does not implement `Clone` or `Copy`.
/// 2. **Irreversible Wave-Function Collapse**: [`Qubit::<Superposition>::measure`] consumes
///    `self` by value, and [`Qubit::<Ground>`] cannot be measured before applying Hadamard.
///
/// ```
/// use enterprise_coin_flip::quantum_simulator::{CoinOutcome, Qubit};
///
/// let outcome = Qubit::prepare().apply_hadamard().measure();
/// assert!(matches!(outcome, CoinOutcome::Heads | CoinOutcome::Tails));
/// ```
///
/// Attempting to clone a qubit fails to compile (No-Cloning Theorem):
///
/// ```compile_fail
/// use enterprise_coin_flip::quantum_simulator::Qubit;
///
/// let q = Qubit::prepare().apply_hadamard();
/// let _clone = q.clone();
/// ```
///
/// Attempting to measure a qubit before applying Hadamard fails to compile:
///
/// ```compile_fail
/// use enterprise_coin_flip::quantum_simulator::Qubit;
///
/// let ground = Qubit::prepare();
/// let _ = ground.measure();
/// ```
///
/// Attempting to measure a qubit twice fails to compile (move semantics enforce collapse):
///
/// ```compile_fail
/// use enterprise_coin_flip::quantum_simulator::Qubit;
///
/// let q = Qubit::prepare().apply_hadamard();
/// let _first = q.measure();
/// let _second = q.measure();
/// ```
#[derive(Debug)]
pub struct Qubit<S: QubitState> {
    amplitudes: [Complex; 2],
    _state: PhantomData<S>,
}

impl<S: QubitState> Qubit<S> {
    #[inline]
    #[must_use]
    pub const fn amplitudes(&self) -> &[Complex; 2] {
        &self.amplitudes
    }
}

impl Qubit<Ground> {
    /// Prepares a fresh qubit in the ground state `|0⟩`.
    #[inline]
    #[must_use]
    pub const fn prepare() -> Self {
        Self {
            amplitudes: [Complex::ONE, Complex::ZERO],
            _state: PhantomData,
        }
    }

    /// Applies the single-qubit Hadamard gate `H`, transitioning `|0⟩` into `|+⟩`.
    #[inline]
    #[must_use]
    pub fn apply_hadamard(self) -> Qubit<Superposition> {
        let inv_sqrt2 = std::f64::consts::FRAC_1_SQRT_2;
        let [a0, a1] = self.amplitudes;
        Qubit {
            amplitudes: [(a0 + a1) * inv_sqrt2, (a0 - a1) * inv_sqrt2],
            _state: PhantomData,
        }
    }
}

impl Qubit<Superposition> {
    /// Collapses the superposition with a caller-supplied RNG, consuming the qubit.
    #[inline]
    #[must_use]
    pub fn measure_with_rng<R: Rng + ?Sized>(self, rng: &mut R) -> CoinOutcome {
        let prob_0 = self.amplitudes[0].mag_sq();
        let sample: f64 = rng.r#gen();
        if sample < prob_0 {
            CoinOutcome::Tails
        } else {
            CoinOutcome::Heads
        }
    }

    /// Collapses the superposition using the thread-local RNG, consuming the qubit.
    #[inline]
    #[must_use]
    pub fn measure(self) -> CoinOutcome {
        let mut rng = rand::thread_rng();
        self.measure_with_rng(&mut rng)
    }
}

pub struct QuantumState {
    pub amplitudes: [Complex; 2],
}

impl QuantumState {
    #[inline]
    #[must_use]
    pub const fn new_zero_state() -> Self {
        QuantumState {
            amplitudes: [Complex::ONE, Complex::ZERO],
        }
    }

    /// Applies the single-qubit Hadamard gate `H`, placing `|0⟩` into an equal superposition.
    ///
    /// ```
    /// use enterprise_coin_flip::quantum_simulator::QuantumState;
    ///
    /// let mut state = QuantumState::new_zero_state();
    /// state.apply_hadamard();
    /// assert!((state.amplitudes[0].mag_sq() - 0.5).abs() < 1e-12);
    /// assert!((state.amplitudes[1].mag_sq() - 0.5).abs() < 1e-12);
    /// ```
    #[inline]
    pub fn apply_hadamard(&mut self) {
        let inv_sqrt2 = std::f64::consts::FRAC_1_SQRT_2;
        let [a0, a1] = self.amplitudes;
        self.amplitudes = [(a0 + a1) * inv_sqrt2, (a0 - a1) * inv_sqrt2];
    }

    #[inline]
    pub fn measure_with_rng<R: Rng + ?Sized>(&self, rng: &mut R) -> u8 {
        let prob_0 = self.amplitudes[0].mag_sq();
        let sample: f64 = rng.r#gen();
        u8::from(sample >= prob_0)
    }

    #[inline]
    pub fn measure(&self) -> u8 {
        let mut rng = rand::thread_rng();
        self.measure_with_rng(&mut rng)
    }
}

/// Prepares a typestate [`Qubit`] in `|0⟩`, applies Hadamard, and collapses it into a [`CoinOutcome`].
#[inline]
#[must_use]
pub fn simulate_coin_outcome() -> CoinOutcome {
    Qubit::prepare().apply_hadamard().measure()
}

/// Prepares a single qubit in `|0⟩`, applies a Hadamard gate, and measures a single bit (`0` or `1`).
///
/// ```
/// use enterprise_coin_flip::quantum_simulator::simulate_coin_flip;
///
/// let bit = simulate_coin_flip();
/// assert!(bit == 0 || bit == 1);
/// ```
#[inline]
#[must_use]
pub fn simulate_coin_flip() -> u8 {
    simulate_coin_outcome().as_bit()
}

/// Simulates `count` independent Hadamard coin flips while reusing the prepared
/// superposition probability and a single thread-local RNG handle.
///
/// For an equal `|+⟩` superposition (`|α₀|² == 0.5`), unpacks 64 independent flips per
/// `RngCore::next_u64` call instead of generating one `f64` per flip.
///
/// ```
/// use enterprise_coin_flip::quantum_simulator::simulate_coin_flips;
///
/// let bits = simulate_coin_flips(64);
/// assert_eq!(bits.len(), 64);
/// assert!(bits.iter().all(|&b| b == 0 || b == 1));
/// ```
pub fn simulate_coin_flips(count: usize) -> Vec<u8> {
    let superposition = Qubit::prepare().apply_hadamard();
    let prob_0 = superposition.amplitudes()[0].mag_sq();
    let mut rng = rand::thread_rng();

    if (prob_0 - 0.5).abs() < 1e-12 {
        let mut results = Vec::with_capacity(count);
        let full_words = count / 64;
        for _ in 0..full_words {
            let mut word = rng.r#gen::<u64>();
            let mut chunk = [0u8; 64];
            for slot in &mut chunk {
                *slot = (word & 1) as u8;
                word >>= 1;
            }
            results.extend_from_slice(&chunk);
        }
        let rem = count % 64;
        if rem > 0 {
            let mut word = rng.r#gen::<u64>();
            for _ in 0..rem {
                results.push((word & 1) as u8);
                word >>= 1;
            }
        }
        return results;
    }

    (0..count)
        .map(|_| u8::from(rng.r#gen::<f64>() >= prob_0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_quantum_simulator_hadamard() {
        let mut state = QuantumState::new_zero_state();
        state.apply_hadamard();

        let inv_sqrt2 = std::f64::consts::FRAC_1_SQRT_2;
        assert!((state.amplitudes[0].re - inv_sqrt2).abs() < 1e-6);
        assert!((state.amplitudes[0].im).abs() < 1e-6);
        assert!((state.amplitudes[1].re - inv_sqrt2).abs() < 1e-6);
        assert!((state.amplitudes[1].im).abs() < 1e-6);
    }

    #[test]
    fn test_typestate_qubit_superposition_and_collapse() {
        let superposition = Qubit::prepare().apply_hadamard();
        assert!((superposition.amplitudes()[0].mag_sq() - 0.5).abs() < 1e-12);
        assert!((superposition.amplitudes()[1].mag_sq() - 0.5).abs() < 1e-12);
        let outcome = superposition.measure();
        assert_eq!(CoinOutcome::from_bit(outcome.as_bit()), outcome);
    }

    #[test]
    fn test_complex_mag_sq() {
        let a = Complex::new(3.0, 4.0);
        let b = Complex::new(1.0, -2.0);
        assert_eq!(a.mag_sq(), 25.0);
        assert_eq!(a + b, Complex::new(4.0, 2.0));
        assert_eq!(a - b, Complex::new(2.0, 6.0));
        assert_eq!(b * 2.0, Complex::new(2.0, -4.0));

        assert_eq!(CoinOutcome::from_bit(0), CoinOutcome::Tails);
        assert_eq!(CoinOutcome::from_bit(1), CoinOutcome::Heads);
        assert_eq!(CoinOutcome::Tails.as_bit(), 0);
        assert_eq!(CoinOutcome::Heads.as_bit(), 1);
        assert_eq!(CoinOutcome::Heads.to_string(), "HEADS");
        assert_eq!(CoinOutcome::Tails.to_string(), "TAILS");

        let ground = Qubit::prepare();
        assert_eq!(ground.amplitudes()[0], Complex::ONE);
        assert_eq!(ground.amplitudes()[1], Complex::ZERO);

        let mut qs = QuantumState::new_zero_state();
        qs.apply_hadamard();
        let bit = qs.measure();
        assert!(bit == 0 || bit == 1);

        let sim_outcome = simulate_coin_outcome();
        assert!(matches!(
            sim_outcome,
            CoinOutcome::Heads | CoinOutcome::Tails
        ));
        let sim_bit = simulate_coin_flip();
        assert!(sim_bit == 0 || sim_bit == 1);
    }

    proptest::proptest! {
        #[test]
        fn prop_complex_mag_sq_non_negative(re in -1e6f64..1e6f64, im in -1e6f64..1e6f64) {
            let c = Complex::new(re, im);
            proptest::prop_assert!(c.mag_sq() >= 0.0);
        }

        #[test]
        fn prop_simulate_coin_flips_length_and_binary(count in 0usize..64) {
            let bits = simulate_coin_flips(count);
            proptest::prop_assert_eq!(bits.len(), count);
            proptest::prop_assert!(bits.iter().all(|&b| b == 0 || b == 1));
        }
    }
}
