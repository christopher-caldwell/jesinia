use gpui_updater_core::{Asset, Error, Release, UpdateSource, Version};
use serde::Deserialize;
use std::time::Duration;

pub(super) const RELEASES: &str = "https://github.com/christopher-caldwell/parakeet_local/releases";
const LATEST: &str =
    "https://api.github.com/repos/christopher-caldwell/parakeet_local/releases/latest";

pub(super) struct GitHubRelease;

impl UpdateSource for GitHubRelease {
    fn fetch_latest(&self) -> Result<Release, Error> {
        let tls = ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(15)))
            .tls_config(tls)
            .user_agent(concat!("Parakeet-Local/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        let metadata: Metadata = agent
            .get(LATEST)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .call()
            .map_err(|error| match error {
                ureq::Error::StatusCode(404) => Error::Http(
                    "GitHub has no publicly available stable release for Parakeet Local yet."
                        .into(),
                ),
                _ => Error::Http(error.to_string()),
            })?
            .body_mut()
            .with_config()
            .limit(1024 * 1024)
            .read_json()
            .map_err(|error| Error::Parse(error.to_string()))?;
        metadata.into_release()
    }
}

#[derive(Deserialize)]
struct Metadata {
    tag_name: String,
    body: Option<String>,
    assets: Vec<ReleaseAsset>,
}

#[derive(Deserialize)]
struct ReleaseAsset {
    name: String,
    browser_download_url: String,
    size: u64,
}

impl Metadata {
    fn into_release(self) -> Result<Release, Error> {
        let version = self.tag_name.strip_prefix('v').unwrap_or_default();
        let version = Version::parse(version)
            .map_err(|_| Error::Parse(format!("Unexpected release tag: {}", self.tag_name)))?;
        if !version.pre.is_empty() || !version.build.is_empty() {
            return Err(Error::Parse(format!(
                "Unexpected release tag: {}",
                self.tag_name
            )));
        }
        // The core's GitHub source matches substrings. Match names exactly so the
        // signature sidecar cannot be selected as the DMG if it appears first.
        let name = format!("Parakeet-Local-{version}-macos-arm64.dmg");
        let url = format!("{RELEASES}/download/{}/{name}", self.tag_name);
        let signature_name = format!("{name}.minisig");
        let signature_url = format!("{url}.minisig");
        let find = |name: &str, url: &str| {
            self.assets.iter().find(|asset| {
                asset.name == name && asset.browser_download_url == url && asset.size > 0
            })
        };
        let dmg = find(&name, &url)
            .ok_or_else(|| Error::Parse(format!("Missing release asset {name}")))?;
        if find(&signature_name, &signature_url).is_none() {
            return Err(Error::VerificationRequired(format!(
                "Missing release asset {signature_name}"
            )));
        }
        let mut release = Release::new(version, Asset::new(name, url, dmg.size));
        release.notes = self.body;
        release.signature_url = Some(signature_url);
        Ok(release)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_the_exact_image_and_signature_even_when_the_signature_is_first() {
        let tag_name = "v0.1.8".to_owned();
        let name = "Parakeet-Local-0.1.8-macos-arm64.dmg";
        let url = format!("{RELEASES}/download/{tag_name}/{name}");
        let dmg = || ReleaseAsset {
            name: name.into(),
            browser_download_url: url.clone(),
            size: 200,
        };
        let unsigned = Metadata {
            tag_name: tag_name.clone(),
            body: None,
            assets: vec![dmg()],
        };
        assert!(matches!(
            unsigned.into_release(),
            Err(Error::VerificationRequired(_))
        ));
        let metadata = Metadata {
            tag_name,
            body: Some("Release notes".into()),
            assets: vec![
                ReleaseAsset {
                    name: format!("{name}.minisig"),
                    browser_download_url: format!("{url}.minisig"),
                    size: 10,
                },
                dmg(),
            ],
        };
        let release = metadata.into_release().unwrap();
        assert_eq!(release.version, Version::new(0, 1, 8));
        assert_eq!(release.asset.url, url);
        assert_eq!(release.asset.size, 200);
        assert_eq!(release.signature_url, Some(format!("{url}.minisig")));
        assert_eq!(release.notes.as_deref(), Some("Release notes"));
    }
}
