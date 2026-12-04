use super::*;
use crate::automation::protocol::{ErrorKind, Reply, Request, Subscription};
use std::io::{Cursor, Read as _, Write as _};
use zip::{ZipWriter, write::SimpleFileOptions};
const EXAMPLE: &[u8] = include_bytes!("../../../../../docs/examples/review-inbox.zip");
const SPEC: &str = include_str!("../../../../../docs/examples/review-inbox/manifest.toml");
const SCRIPT: &str = include_str!("../../../../../docs/examples/review-inbox/review_inbox.py");

fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in files {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

#[test]
fn the_distributed_zip_contains_current_sources() {
    let mut zip = zip::ZipArchive::new(Cursor::new(EXAMPLE)).unwrap();
    for (name, expected) in [("manifest.toml", SPEC), ("review_inbox.py", SCRIPT)] {
        let mut contents = String::new();
        zip.by_name(name).unwrap().read_to_string(&mut contents).unwrap();
        assert_eq!(contents, expected);
    }
}

#[tokio::test]
async fn unsafe_or_incomplete_packages_leave_no_installation() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("plugins");
    let file = temp.path().join("upload.zip");
    let absolute = SPEC.replace("review_inbox.py", "/usr/bin/python3");
    for extra in [
        "../outside",
        "dir/../../outside",
        "C:/program.exe",
        "a\\b",
        "file:stream",
        "CON.txt",
        "foo/NUL",
        "a.",
        "a//b",
        "dir/lpt1.x",
    ] {
        fs::write(&file, zip(&[(extra, b"x"), (MANIFEST, SPEC.as_bytes())])).unwrap();
        assert!(install(&root, &file).await.is_err(), "{extra}");
    }
    for bytes in [
        zip(&[("README", b"missing manifest")]),
        zip(&[(MANIFEST, absolute.as_bytes()), ("review_inbox.py", SCRIPT.as_bytes())]),
        zip(&[(MANIFEST, SPEC.as_bytes()), ("foo/A", b"a"), ("Foo/b", b"b")]),
        zip(&[(MANIFEST, SPEC.as_bytes()), ("review_inbox.py", b"print(0)")]),
    ] {
        fs::write(&file, bytes).unwrap();
        assert!(install(&root, &file).await.is_err());
    }
    let mut link = ZipWriter::new(Cursor::new(Vec::new()));
    link.add_symlink("shortcut", "../outside", SimpleFileOptions::default()).unwrap();
    fs::write(&file, link.finish().unwrap().into_inner()).unwrap();
    assert!(install(&root, &file).await.is_err());
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    assert!(!temp.path().join("outside").exists());
}

#[tokio::test]
async fn independent_installs_share_a_complete_package_and_uninstall_preserves_data() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("plugins");
    let file = temp.path().join("source.zip");
    fs::write(&file, EXAMPLE).unwrap();
    let (a, b) = tokio::try_join!(install(&root, &file), install(&root, &file)).unwrap();
    assert_eq!(a.manifest, b.manifest);
    assert_ne!(a.created, b.created);
    assert!(is_managed(&root, &a.manifest));
    fs::remove_file(&file).unwrap();
    let plugin = ExternalPlugin::load(&a.manifest).await.unwrap();
    let request = |repo: &str| Request::ReadContext {
        subscription: Subscription {
            repository: repo.to_owned(),
            event_kind: "review_request".into(),
            branches: vec![],
            ignore_drafts: false,
        },
    };
    let options = BTreeMap::from([("repository".into(), "demo/custom".into())]);
    assert!(
        matches!(plugin.call_for_binding(&request("demo/custom"),"bot-A",&options).await.unwrap(),Reply::Material(m) if m.available && m.text.contains("demo/custom · main"))
    );
    assert_eq!(
        plugin
            .call_for_binding(&request("demo/custom"), "bot-B", &BTreeMap::new())
            .await
            .unwrap_err()
            .kind,
        ErrorKind::Unsupported
    );
    plugin.call_for_binding(&request("demo"), "bot-B", &BTreeMap::new()).await.unwrap();
    let data = root.join("data/review-inbox");
    assert_eq!(fs::read_dir(&data).unwrap().count(), 2);
    assert!(uninstall(&root, &file).await.is_err());
    uninstall(&root, &a.manifest).await.unwrap();
    assert!(!a.manifest.exists());
    assert_eq!(fs::read_dir(&data).unwrap().count(), 2);
}

#[cfg(unix)]
#[tokio::test]
async fn old_registration_copies_its_db_and_normalizes_interpreter_without_running_code() {
    let temp = tempfile::tempdir().unwrap();
    let old = temp.path().join("old");
    fs::create_dir(&old).unwrap();
    let root = temp.path().join("managed");
    let dir = temp.path().join("example.zip");
    fs::write(&dir, EXAMPLE).unwrap();
    let description = install(&root, &dir).await.unwrap().description;
    let manifest = old.join("old.toml");
    let spec = SPEC.replace(
        "runtime = \"python3\"\ncommand = \"review_inbox.py\"",
        "command = \"/usr/bin/python3\"\nargs=[\"./review_inbox.py\"]",
    );
    fs::write(&manifest, spec).unwrap();
    fs::write(
        old.join("review_inbox.py"),
        "raise RuntimeError('must not execute during migration')",
    )
    .unwrap();
    fs::write(old.join("inbox.sqlite3"), b"saved-local-data").unwrap();
    let moved = migrate(&root, &manifest, &description).await.unwrap();
    assert!(moved.created);
    let next = migrate(&root, &manifest, &description).await.unwrap();
    assert_eq!(next.manifest, moved.manifest);
    assert!(!next.created);
    assert!(manifest.exists());
    let copied = moved.manifest.with_file_name("inbox.sqlite3");
    assert_eq!(fs::read(copied).unwrap(), b"saved-local-data");
}

#[tokio::test]
async fn uninstall_keeps_the_latest_legacy_database_and_its_receipts() {
    use crate::automation::protocol::Finding;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("plugins");
    let old = temp.path().join("old");
    fs::create_dir(&old).unwrap();
    let manifest = old.join(MANIFEST);
    fs::write(&manifest, SPEC).unwrap();
    fs::write(old.join("review_inbox.py"), SCRIPT).unwrap();
    let description = ExternalPlugin::from_manifest(&manifest).unwrap().description().clone();
    fs::write(&manifest, SPEC.replace("review_inbox.py", "./../review_inbox.py")).unwrap();
    assert!(migrate(&root, &manifest, &description).await.is_err());
    fs::write(&manifest, SPEC.replace("review_inbox.py", "./review_inbox.py")).unwrap();
    let moved = migrate(&root, &manifest, &description).await.unwrap();
    let plugin = ExternalPlugin::load(&moved.manifest).await.unwrap();
    let subscription = Subscription {
        repository: "demo".into(),
        event_kind: "review_request".into(),
        branches: vec![],
        ignore_drafts: false,
    };
    let request = Request::Poll { subscription: subscription.clone(), cursor: None };
    let Reply::Page(page) = plugin.call(&request).await.unwrap() else { panic!("expected page") };
    let publish = |reconcile_only| Request::Publish {
        subscription: subscription.clone(),
        event: page.events[0].clone(),
        finding: Finding { severity: None, body: "Комментарий".into(), position: None },
        signature: "🔎 Codex".into(),
        key: "after-migration".into(),
        reconcile_only,
    };
    let receipt = plugin.call(&publish(false)).await.unwrap();
    assert!(matches!(&receipt, Reply::Published(r) if r.id == "after-migration"));
    assert!(!old.join("inbox.sqlite3").exists());
    uninstall(&root, &moved.manifest).await.unwrap();
    assert!(!moved.manifest.exists());
    let data = root.join("data");
    let backup = fs::read_dir(&data).unwrap().next().unwrap().unwrap().path();
    let restored = ExternalPlugin::load(&backup.join("package").join(MANIFEST)).await.unwrap();
    assert_eq!(restored.call(&publish(true)).await.unwrap(), receipt);
    let again = migrate(&root, &manifest, &description).await.unwrap();
    uninstall(&root, &again.manifest).await.unwrap();
    assert_eq!(fs::read_dir(data).unwrap().count(), 2);
    assert_eq!(restored.call(&publish(true)).await.unwrap(), receipt);
}

#[cfg(unix)]
#[tokio::test]
async fn cleanup_refuses_symlinked_package_and_migration_refuses_symlinked_inputs() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("plugins");
    let file = temp.path().join("package.zip");
    fs::write(&file, EXAMPLE).unwrap();
    let installed = install(&root, &file).await.unwrap();
    let old = temp.path().join("external");
    fs::create_dir(&old).unwrap();
    fs::write(old.join(MANIFEST), SPEC).unwrap();
    symlink(installed.manifest.with_file_name("review_inbox.py"), old.join("review_inbox.py"))
        .unwrap();
    assert!(migrate(&root, &old.join(MANIFEST), &installed.description).await.is_err());
    let alias = root.join(format!("pkg-{}", "0".repeat(64)));
    symlink(&old, &alias).unwrap();
    assert!(uninstall(&root, &alias.join(MANIFEST)).await.is_err());
    assert!(old.join(MANIFEST).exists());
    fs::remove_file(old.join("review_inbox.py")).unwrap();
    fs::write(old.join("review_inbox.py"), SCRIPT).unwrap();
    let imported = migrate(&root, &old.join(MANIFEST), &installed.description).await.unwrap();
    symlink(&old, root.join("data")).unwrap();
    assert!(uninstall(&root, &imported.manifest).await.is_err());
    assert!(imported.manifest.exists());
    assert_eq!(fs::read_dir(old).unwrap().count(), 2);
}

#[test]
fn rejects_excessive_parameters_before_the_plugin_is_called() {
    assert!(validate_parameters(&BTreeMap::from([("x".into(), "a".repeat(2049))])).is_err());
    assert!(validate_parameters(&BTreeMap::from([("x".into(), "a\nb".into())])).is_err());
}

#[test]
fn archive_count_is_limited_before_extraction_and_russian_entry_names_are_supported() {
    let dir = tempfile::tempdir().unwrap();
    let names = (0..=MAX_FILES).map(|i| format!("item-{i}")).collect::<Vec<_>>();
    let entries = names.iter().map(|name| (name.as_str(), b"x".as_slice())).collect::<Vec<_>>();
    let bytes = zip(&entries);
    let file = dir.path().join("package.zip");
    fs::write(&file, bytes).unwrap();
    let root = dir.path().join("plugins");
    assert!(archive::stage(&root, &file).is_err());
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    assert_eq!(relative("программа/отчёт.py").unwrap(), PathBuf::from("программа/отчёт.py"));
    assert!(relative("COM¹.txt").is_err());
}

#[test]
fn context_is_optional_and_validates_replies_against_material_limits() {
    use crate::automation::protocol::{Capability, Material};
    let sub = Subscription {
        repository: "demo".into(),
        event_kind: "review_request".into(),
        branches: vec![],
        ignore_drafts: false,
    };
    let request = Request::ReadContext { subscription: sub };
    let mut description = Description {
        id: "test".into(),
        name: "Context".into(),
        publish_kinds: vec![],
        event_kinds: vec!["review_request".into()],
        capabilities: vec![Capability::Poll, Capability::Inspect],
    };
    assert_eq!(request.validate(&description).unwrap_err().kind, ErrorKind::Unsupported);
    description.capabilities.push(Capability::ReadContext);
    request.validate(&description).unwrap();
    assert!(
        request
            .validate_reply(&Reply::Material(Material {
                available: true,
                version: "r".into(),
                text: "x".repeat(128 * 1024 + 1)
            }))
            .is_err()
    );
}
