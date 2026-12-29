//! Briques de traitement du signal. Toutes sont sans allocation après construction.

mod biquad;
mod delay;
mod eq;
mod filter;
mod gain;

pub use biquad::{Biquad, Coeffs};
pub use delay::{DelayLine, MAX_DELAY_S};
pub use eq::{ThreeBandEq, eq_knob_to_gain};
pub use filter::KnobFilter;
pub use gain::{Smoothed, crossfade_gains, db_to_gain, soft_clip};
