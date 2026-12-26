//! A search of source text on a strong NVIDIA card. keeper.rs is what the rest of the program knows
//! of it: when the card is loaded, and one question to it. engine.rs is the side of the background
//! process: it knows what stands where and never calls the driver. cuda.rs is the other side, a
//! small process of the same executable that owns the card.
//!
//! The kernels are kernels/search.cu; kernels/search.ptx is made from it (examples/gpu_lab.rs) and
//! goes into the executable.

pub mod answer;
pub mod automaton;
#[cfg(windows)]
pub mod cuda;
#[cfg(windows)]
pub mod engine;
pub mod keeper;
pub mod layout;
pub mod vram;

use answer::{Fault, Told};
use automaton::Program;
use layout::Slot;
use vram::{Card, CardTime, Now};

/// The kernels, made from kernels/search.cu for compute capability 8.0. The driver compiles them
/// for its card.
pub const PTX: &str = include_str!("kernels/search.ptx");

/// The card as the keeper uses it: engine.rs, and in the tests a stand-in that every system has.
pub trait Side: Send {
    /// Gives a text a place on the card. It goes there with the next search at the latest.
    fn put(&mut self, text: &[u8]) -> Result<Slot, Fault>;
    /// The place of a text is free for another one. false: the slot was freed before.
    fn free(&mut self, slot: Slot) -> bool;
    /// Brings what waits to the card.
    fn flush(&mut self) -> Result<(), Fault>;
    /// Gives the VRAM of the blocks without a text back to the card, and says how many they were.
    fn trim(&mut self) -> Result<u32, Fault>;
    /// The readings that the VRAM policy (vram.rs) decides on.
    fn look(&mut self) -> Result<Now, Fault>;
    fn card(&self) -> Card;
    /// The time of the last measured search, once the card has told it: with look() at the latest.
    fn card_time(&self) -> CardTime;
    /// The lines of these texts that match, or that PCRE2 must check.
    fn search(&mut self, program: &Program, wanted: &[Slot]) -> Result<Told, Fault>;
}

/// FNV-1a without the carriage returns: names the kernels from which the PTX was made.
pub fn hash(text: &str) -> u64 {
    text.bytes()
        .filter(|b| *b != b'\r')
        .fold(0xcbf2_9ce4_8422_2325, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use automaton::KERNELS;
    use layout::COMMON;

    #[test]
    fn the_ptx_is_that_of_the_kernels_beside_it() {
        let source = include_str!("kernels/search.cu");
        let first = PTX.lines().next().unwrap();
        assert!(
            first.contains(&format!("fnv1a {:016x},", hash(source))),
            "run gpu_lab ptx, then its check and pairs"
        );
        for (kernel, name) in KERNELS {
            let bytes = COMMON + 4 * kernel.words();
            let declared = format!("{}_param_0[{bytes}]", name.to_str().unwrap());
            assert!(PTX.contains(&declared), "{declared}");
            // What a launch takes at most.
            assert!(bytes <= 32_764);
        }
        assert!(PTX.contains("place_param_0[128]"));
    }
}
