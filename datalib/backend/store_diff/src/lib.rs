//! Whether two stores hold the same thing, decided one way for every test
//! that asks: the live bake across a reset, and the upgrade test between a
//! library an older build left and one this build makes afresh
//! (README.md beside this file).

pub mod content;
pub mod grid_index;
pub mod plain;
pub mod volatile;
