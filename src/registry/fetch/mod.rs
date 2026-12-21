//! Template fetching from remote sources.
//!
//! This module provides fetchers for HTTP and Git-based template sources.

pub mod git;
mod git_pin;
mod git_proxy;
mod git_version;
pub mod http;

pub use git::{validate_git_url, GitFetchResult, GitFetcher};
pub use http::{FetchResponse, HttpFetchError, HttpFetcher};
