//! Wire format for HATOS observability records.
//!
//! The codec lives in the permissively licensed `hatos-obs-record` crate so
//! the host gateway can decode records without linking `kernel-core`; this
//! module re-exports it so kernel paths stay `kernel_core::obs::record::*`.

pub use hatos_obs_record::*;
