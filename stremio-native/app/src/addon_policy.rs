//! Shared install policy, independent of the runtime/model lock.

pub fn normalize_manifest_address(address: &str) -> String {
    let trimmed = address.trim();
    match trimmed.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("stremio") => {
            format!("https://{rest}")
        }
        _ => trimmed.to_owned(),
    }
}

/// Instance IDs vary; defaults must not replace a user's configured provider.
pub fn same_addon_family(installed: &str, expected: &str) -> bool {
    installed == expected
        || (installed.starts_with("stremio.addons.mediafusion|")
            && expected.starts_with("stremio.addons.mediafusion|"))
        || (installed.ends_with(".stremthru.torz") && expected.ends_with(".stremthru.torz"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stremio_links_keep_configuration_path_and_query() {
        assert_eq!(normalize_manifest_address("  StReMiO://example.org/a%2Fb/manifest.json?x=1  "),
            "https://example.org/a%2Fb/manifest.json?x=1");
        assert_eq!(normalize_manifest_address("https://example.org/manifest.json"),
            "https://example.org/manifest.json");
        // Validation of HTTP/non-HTTP schemes is still enforced by the caller.
        assert_eq!(normalize_manifest_address("file:///tmp/manifest.json"),
            "file:///tmp/manifest.json");
    }

    #[test]
    fn configured_provider_instances_are_not_replaced_by_defaults() {
        assert!(same_addon_family("stremio.addons.mediafusion|private", "stremio.addons.mediafusion|elfhosted"));
        assert!(same_addon_family("xyz.13377001.stremthru.torz", "com.elfhosted.stremthru.torz"));
        assert!(same_addon_family("com.torrentsdb.addon", "com.torrentsdb.addon"));
        assert!(!same_addon_family("unrelated.torz", "com.elfhosted.stremthru.torz"));
        assert!(!same_addon_family("stremio.comet.fast", "com.keopps.peerflix"));
    }
}
