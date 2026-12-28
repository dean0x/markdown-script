//! Data source input boundaries.

mod convert;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod decides;
pub(crate) mod decl;
pub(crate) mod digest;
pub(crate) mod encode;
pub(crate) mod envelope;
pub(crate) mod graph;
pub(crate) mod path;
pub(crate) mod policy;
mod refs;
pub(crate) mod request;
pub(crate) mod resolve;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod sends;
pub(crate) mod step;
pub(crate) mod url;
pub(crate) mod wire;

pub(crate) use convert::{convert, parse_json_expression, Accept, DataInput, DataLabel};

#[cfg(test)]
mod convert_tests;
#[cfg(test)]
mod corpus_tests;
#[cfg(test)]
mod digest_tests;
#[cfg(test)]
mod encode_tests;
#[cfg(test)]
mod envelope_tests;
#[cfg(test)]
mod policy_tests;
#[cfg(test)]
mod request_tests;
#[cfg(test)]
mod step_tests;
#[cfg(test)]
mod url_tests;
#[cfg(test)]
mod wire_tests;
