use super::*;
use crate::updates::install;
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{Value, json};
use std::{fs, io};

fn manifest() -> Value {
    let obj = json!({"size":1,"sha256":"aa".repeat(32)});
    json!({"product":"forge-desk","target":TARGET,"channel":channel(),"version":"99.0.0",
        "schema":11,"expires":4102444800u64,"exe":obj,"full":obj})
}

fn signed(meta: &Value) -> Result<Option<Release>> {
    let key = Ed25519KeyPair::from_seed_unchecked(&[19; 32]).unwrap();
    let bytes = serde_json::to_vec(meta)?;
    verify(
        &bytes,
        key.sign(&bytes).as_ref(),
        key.public_key().as_ref(),
        VERSION,
    )
}

#[test]
fn github_releases_root_and_redirect_allowlist_are_strict() {
    let (gh, is_gh) =
        normalize_feed_root("https://github.com/yitom486/forge-desk/releases/latest/download")
            .unwrap();
    assert!(is_gh);
    assert_eq!(
        gh.join("windows-x64.json").unwrap().as_str(),
        "https://github.com/yitom486/forge-desk/releases/latest/download/windows-x64.json"
    );

    let (custom, is_gh) = normalize_feed_root("https://updates.example.org/feed").unwrap();
    assert!(!is_gh);
    assert_eq!(
        custom.join("windows-x64.json").unwrap().as_str(),
        format!(
            "https://updates.example.org/feed/{}/windows-x64.json",
            channel()
        )
    );

    assert!(allowed_github_redirect(
        &Url::parse("https://objects.githubusercontent.com/github-production-release-asset/x")
            .unwrap()
    ));
    assert!(allowed_github_redirect(
        &Url::parse("https://release-assets.githubusercontent.com/file.zst").unwrap()
    ));
    assert!(!allowed_github_redirect(
        &Url::parse("http://objects.githubusercontent.com/file.zst").unwrap()
    ));
    assert!(!allowed_github_redirect(
        &Url::parse("https://evil.example.org/file.zst").unwrap()
    ));
    assert!(!allowed_github_redirect(
        &Url::parse("https://user@github.com/file.zst").unwrap()
    ));
}

#[test]
fn rejects_tampered_wrong_platform_expired_and_schema_changes() {
    let mut meta = manifest();
    assert!(signed(&meta).unwrap().is_some());
    let key = Ed25519KeyPair::from_seed_unchecked(&[19; 32]).unwrap();
    let sig = key.sign(&serde_json::to_vec(&meta).unwrap());
    meta["version"] = json!("98.0.0");
    assert!(
        verify(
            &serde_json::to_vec(&meta).unwrap(),
            sig.as_ref(),
            key.public_key().as_ref(),
            VERSION
        )
        .is_err()
    );
    for (field, bad) in [
        ("target", json!("linux")),
        ("channel", json!("other")),
        ("expires", json!(0)),
        ("schema", json!(12)),
        ("product", json!("other")),
    ] {
        let mut meta = manifest();
        meta[field] = bad;
        assert!(signed(&meta).is_err());
    }
    meta["version"] = json!(VERSION);
    assert!(signed(&meta).unwrap().is_none());
    meta["version"] = json!("0.0.1");
    assert!(signed(&meta).unwrap().is_none());
    let mut meta = manifest();
    meta["full"]["size"] = json!(MAX_BYTES + 1);
    assert!(signed(&meta).is_err());
}

fn object(data: &[u8]) -> Value {
    json!({"size":data.len(),"sha256":digest(data)})
}

#[test]
fn patch_reconstructs_identical_bytes_and_other_bases_use_full_payload() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("forge-desk.exe");
    let old = (0..4096u32)
        .flat_map(|v| v.to_le_bytes())
        .collect::<Vec<_>>();
    let mut new = old.clone();
    new.extend_from_slice(b"next version");
    let mut encoder = zstd::stream::write::Encoder::with_ref_prefix(Vec::new(), 3, &old).unwrap();
    encoder.write_all(&new).unwrap();
    let patch = encoder.finish().unwrap();
    let full = zstd::encode_all(&new[..], 3).unwrap();
    assert!(patch.len() < full.len());
    let mut meta = manifest();
    meta["full"] = object(&full);
    meta["delta"] = json!({"base":digest(&old),"patch":object(&patch)});
    meta["exe"] = object(&new);
    let release = signed(&meta).unwrap().unwrap();
    fs::write(&exe, &old).unwrap();
    let staged = stage(&release, &exe, |_| Ok(patch.clone())).unwrap();
    assert!(staged.incremental);
    assert_eq!(fs::read(&staged.path).unwrap(), new);
    let mut downloads = 0;
    let recovered = stage(&release, &exe, |obj| {
        downloads += 1;
        if obj.sha256 == digest(&patch) {
            return Ok(vec![0; patch.len()]);
        }
        Ok(full.clone())
    })
    .unwrap();
    assert_eq!(downloads, 2);
    assert!(!recovered.incremental);
    assert_eq!(fs::read(&recovered.path).unwrap(), new);
    fs::write(&exe, b"another release").unwrap();
    assert!(install::prepare(staged, &exe).is_err());
    let staged = stage(&release, &exe, |_| Ok(full.clone())).unwrap();
    assert!(!staged.incremental);
    assert_eq!(fs::read(&staged.path).unwrap(), new);
    fs::write(&staged.path, b"tampered").unwrap();
    assert!(install::prepare(staged, &exe).is_err());
}

#[test]
fn interrupted_or_corrupt_transfers_and_launch_failure_keep_old_exe() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("forge-desk.exe");
    fs::write(&exe, b"previous").unwrap();
    let new = b"updated";
    let full = zstd::encode_all(&new[..], 3).unwrap();
    let mut meta = manifest();
    meta["full"] = object(&full);
    meta["exe"] = object(new);
    let release = signed(&meta).unwrap().unwrap();
    assert!(stage(&release, &exe, |_| anyhow::bail!("offline")).is_err());
    assert!(stage(&release, &exe, |_| Ok(full[..3].to_vec())).is_err());
    assert!(stage(&release, &exe, |_| Ok(vec![0; full.len()])).is_err());
    let mut wrong = release.clone();
    wrong.exe.size = 2;
    assert!(stage(&wrong, &exe, |_| Ok(full.clone())).is_err());
    let prepare =
        || install::prepare(stage(&release, &exe, |_| Ok(full.clone())).unwrap(), &exe).unwrap();
    assert!(
        prepare()
            .install(&exe, |_| Err(io::Error::other("failed")))
            .is_err()
    );
    assert_eq!(fs::read(&exe).unwrap(), b"previous");
    let backup = prepare()
        .install(&exe, |path| {
            assert_eq!(fs::read(path)?, new);
            Ok(())
        })
        .unwrap();
    assert_eq!(fs::read(&exe).unwrap(), new);
    assert!(
        dir.path()
            .read_dir()
            .unwrap()
            .flatten()
            .any(|e| fs::read(e.path()).unwrap() == b"previous")
    );
    assert!(install::rollback(&exe, &backup, &digest(b"previous"), &digest(b"changed")).is_err());
    assert_eq!(fs::read(&exe).unwrap(), new);
    install::rollback(&exe, &backup, &digest(b"previous"), &digest(new)).unwrap();
    assert_eq!(fs::read(&exe).unwrap(), b"previous");
}

#[test]
fn transfer_retries_only_transient_errors() {
    let mut calls = 0;
    let ok = retry(|i| {
        calls += 1;
        if i < 3 {
            return Err(Temporary("interrupted".into()).into());
        }
        Ok(9)
    });
    assert_eq!(ok.unwrap(), 9);
    assert_eq!(calls, 3);
    let mut attempts = 0;
    let res: Result<()> = retry(|_| {
        attempts += 1;
        anyhow::bail!("invalid signature")
    });
    assert!(res.is_err());
    assert_eq!(attempts, 1);
}

#[cfg(target_os = "linux")]
#[test]
fn deb_helper_reverifies_signed_payload_and_rejects_mutations() {
    let payload = b"!<arch>\nfixture";
    let mut meta = manifest();
    meta["full"] = object(payload);
    let release = signed(&meta).unwrap().unwrap();
    let staged = stage_deb(release, payload).unwrap();
    let mut input = staged.proof;
    input.extend(fs::read(staged.path).unwrap());
    let pair = Ed25519KeyPair::from_seed_unchecked(&[19; 32]).unwrap();
    let mut output = Vec::new();
    receive_deb(&input[..], &mut output, pair.public_key().as_ref()).unwrap();
    assert_eq!(output, payload);
    for pos in [0, 6, input.len() - payload.len() - 1, input.len() - 1] {
        let mut bad = input.clone();
        bad[pos] ^= 1;
        let mut output = Vec::new();
        assert!(receive_deb(&bad[..], &mut output, pair.public_key().as_ref()).is_err());
        assert!(output.is_empty());
    }
}

// scripts/test-update.py creates a disposable HTTPS server and signing key.
// The test never executes the downloaded file or modifies the running binary.
#[test]
fn publisher_round_trip() {
    let Some(dir) = std::env::var_os("FORGEDESK_TEST_FEED") else {
        // Ordinary CI still checks a real signed release with the current version.
        let mut meta = manifest();
        meta["version"] = json!(VERSION);
        assert!(signed(&meta).unwrap().is_none());
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let mut feed = CONFIGURED
        .then(Feed::open)
        .expect("test feed must enable updates")
        .unwrap();
    assert_eq!(feed.root.host_str(), Some("127.0.0.1"));
    let ca = reqwest::Certificate::from_pem(&fs::read(dir.join("ca.pem")).unwrap()).unwrap();
    feed.client = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .add_root_certificate(ca)
        .build()
        .unwrap();
    let bytes = feed.get(&format!("{TARGET}.json"), MANIFEST_LIMIT).unwrap();
    let sig = feed.get(&format!("{TARGET}.sig"), 64).unwrap();
    assert!(verify(&bytes, &sig, &feed.key, VERSION).unwrap().is_none());
    let release = verify(&bytes, &sig, &feed.key, "0.0.0").unwrap().unwrap();
    #[cfg(target_os = "linux")]
    {
        let payload = feed
            .get(
                &format!("forge-desk_{}_amd64.deb", release.version),
                release.full.size,
            )
            .unwrap();
        let staged = stage_deb(release, &payload).unwrap();
        assert_eq!(fs::read(staged.path).unwrap(), payload);
    }
    #[cfg(windows)]
    {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("forge-desk.exe");
        fs::copy(dir.join("base.exe"), &exe).unwrap();
        let get = |obj: &Object| feed.get(&format!("{}.zst", obj.sha256), obj.size);
        let staged = stage(&release, &exe, get).unwrap();
        assert!(staged.incremental);
        let bytes = fs::read(&staged.path).unwrap();
        assert_eq!(bytes, fs::read(dir.join("target.exe")).unwrap());
        fs::write(&exe, b"other").unwrap();
        assert_eq!(
            fs::read(&stage(&release, &exe, get).unwrap().path).unwrap(),
            bytes
        );
    }
}
