//! Java on the Kotlin server. The `kotlin` adapter is also registered for Java, and a policy picks
//! per worktree which of `kotlin` and `jdtls` serves Java: `kotlin` where the effective Kotlin
//! server is IntelliJ and IntelliJ is installed or may be downloaded, `jdtls` everywhere else. One
//! adapter name serves both languages, so a mixed project on IntelliJ runs one server process.
//!
//! The answer of each worktree is cached here by its `KotlinProjectManager`; the policy only reads
//! the cache. A change of the answer is a switch: while it runs, Java allows neither server and
//! Kotlin does not allow `kotlin` in that worktree, so `reapply_server_policy` stops every old
//! server before any new one starts. Java never has both servers allowed, not even mid-switch.

pub use bongos_jdk::{
    JAVA_LANGUAGE, JAVA_LANGUAGE_ID, JDTLS_ADAPTER, JavaRoutes, JavaServer, JavaServerPolicy,
    MIXED_JVM_NOTICE, MIXED_JVM_NOTICE_KEY,
};

#[cfg(test)]
#[path = "java_tests.rs"]
mod tests;
