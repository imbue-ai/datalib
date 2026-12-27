//! What every source of numbers over time shares: a whole source of
//! sensors (`sensors`, and its `page`), its time series and the chart
//! element a page draws them with (`time_series`), and the words a
//! provider's metric table is written in (`units`). A provider keeps its
//! own metric table and how its rows read.

pub mod kinds;
pub mod page;
pub mod sensors;
pub mod series;
pub mod sums;
pub mod text;
pub mod time_series;
pub mod units;
