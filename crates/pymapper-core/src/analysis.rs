//! Whole-program analyses. Each analysis declares a cost class; expensive ones are gated.

mod cells;
pub mod coupling;
pub mod cycles;
pub mod deadcode;
pub mod dupes;
pub mod hotspot;
pub mod layers;
pub mod testfiles;
