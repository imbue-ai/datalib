//! The render half of the `pdf` provider: each PDF the scan found, as a
//! document of its pages, in the folders its paths name (TRANSLATE.md).
//! The download half is [`datalib_etl_pdf`].

pub mod convert;
pub mod document;
pub mod ids;
pub mod kinds;
pub mod organize;
pub mod processor;
