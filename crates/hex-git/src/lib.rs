//! hex's git workflow, the same whichever tool does the git work: the
//! account a repo uses (profiles), hooks set in the repo's config beside
//! its own, local checks, pushing, and opening pull requests on GitHub and
//! Azure DevOps. Quiet on success, loud on failure. See docs/GIT.md.
//!
//! The `hex-git` binary runs the hooks and `hex-git pr`; hexd uses this
//! library to turn the workflow on and to publish finished work.

pub mod body;
pub mod checks;
pub mod events;
pub mod exec;
pub mod git;
pub mod hook;
pub mod profile;
pub mod publish;
pub mod push;
pub mod scm;
pub mod settings;
pub mod setup;
pub mod workflow;

pub use settings::Settings;
