//! Test fixtures shared by the crates' tests: isolated real git repositories ([`git`]) and a fake
//! HTTP server over the fake HTTP client ([`http`]). It needs no `gpui`.

pub mod git;
pub mod http;
