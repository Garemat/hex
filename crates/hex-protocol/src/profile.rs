//! Profiles: a second hex beside the usual one (`HEX_PROFILE=dev`), with its
//! own daemon, socket, state folder and sandboxes, so hex can be developed
//! from inside hex. Settings in `~/.config/hex` stay shared.

/// Env var naming the profile; unset or empty is the usual hex.
pub const ENV_PROFILE: &str = "HEX_PROFILE";

/// The profile's name, if one is set. Only lowercase letters, digits and
/// `-` are kept, so it's safe in paths and sandbox names.
pub fn name() -> Option<String> {
    clean(&std::env::var(ENV_PROFILE).ok()?)
}

fn clean(raw: &str) -> Option<String> {
    let n: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(16)
        .collect();
    let n = n.trim_matches('-').to_owned();
    (!n.is_empty()).then_some(n)
}

/// `base` for the usual hex, `base-<profile>` under a profile: the state
/// folder (`hex`, `hex-dev`) and the socket (`hexd`, `hexd-dev`).
pub fn named(base: &str) -> String {
    suffixed(base, name().as_deref())
}

fn suffixed(base: &str, profile: Option<&str>) -> String {
    match profile {
        Some(p) => format!("{base}-{p}"),
        None => base.to_owned(),
    }
}

/// How hexd's sandbox names start (`hex-`, `hexdev-`): each daemon lists
/// and answers for its own sandboxes only.
pub fn sandbox_prefix() -> String {
    format!("hex{}-", name().unwrap_or_default())
}

/// A daemon or window started from inside a hex session inherits that
/// session's id and socket, which belong to the hex running the session.
/// Forget them, so this one picks its own socket by its profile.
///
/// # Safety
/// Call before any other thread starts.
pub unsafe fn leave_session() {
    if std::env::var_os(crate::ENV_SESSION_ID).is_some() {
        // SAFETY: the caller guarantees no other threads are running.
        unsafe {
            std::env::remove_var(crate::ENV_SESSION_ID);
            std::env::remove_var(crate::ENV_SOCKET);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean("dev"), Some("dev".into()));
        assert_eq!(clean(" Dev/../x "), Some("devx".into()));
        assert_eq!(clean("--"), None);
        assert_eq!(clean(""), None);
        assert_eq!(suffixed("hex", Some("dev")), "hex-dev");
        assert_eq!(suffixed("hex", None), "hex");
    }
}
