#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Modal's gRPC API.
//!
//! Generated from `proto/api.proto`, a copy of the file Modal publishes
//! (Apache-2.0) in <https://github.com/modal-labs/modal-client>. Refresh it
//! with `scripts/refresh-proto.sh`.

/// The `modal.client` protobuf package.
// Generated code: neither its style nor its documentation is ours.
#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    deprecated,
    rustdoc::all
)]
pub mod api {
    tonic::include_proto!("modal.client");
}

/// The modal-client version whose API this follows, sent to the server.
pub const CLIENT_VERSION: &str = include_str!("../proto/VERSION").trim_ascii();
