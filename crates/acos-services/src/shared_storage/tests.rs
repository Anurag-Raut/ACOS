use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use acos_parcel::BinderId;
use rustix::fs::OFlags;

use super::index::{Collection, QueryOptions, Values, TYPE_IMAGE};
use super::paths::relative;
use super::{SharedStorage, StorageCaller};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.cache/tmp")
            .join(format!("shared-storage-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn storage_root(&self) -> PathBuf {
        self.0.join("session.storage")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn app(package: &str) -> StorageCaller {
    StorageCaller {
        package: package.into(),
        target_sdk: 34,
        ..StorageCaller::default()
    }
}

fn open(volume: &Arc<Mutex<SharedStorage>>, caller: &StorageCaller, rel: &str) -> Result<usize, i32> {
    let flags = (OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC).bits() as i32;
    volume
        .lock()
        .unwrap()
        .open(caller, rel, flags)
        .map(|opened| {
            use std::io::Write;
            let mut file = std::fs::File::from(opened.fd);
            file.write_all(b"hello").unwrap();
            file.metadata().unwrap().len() as usize
        })
}

fn read(volume: &Arc<Mutex<SharedStorage>>, caller: &StorageCaller, rel: &str) -> Result<Vec<u8>, i32> {
    let flags = OFlags::RDONLY.bits() as i32;
    let opened = volume.lock().unwrap().open(caller, rel, flags)?;
    let mut file = std::fs::File::from(opened.fd);
    let mut bytes = Vec::new();
    use std::io::Read;
    file.read_to_end(&mut bytes).unwrap();
    Ok(bytes)
}

#[test]
fn first_access_creates_the_private_volume_and_defaults() {
    let scratch = Scratch::new();
    let root = scratch.storage_root();
    let volume = SharedStorage::for_session(&root);
    assert!(!root.join("@shared").exists());
    assert!(!volume.lock().unwrap().is_open());

    let listed = volume
        .lock()
        .unwrap()
        .list(&StorageCaller::shell(), "")
        .unwrap();
    let names: Vec<&str> = listed.iter().map(|(name, _, _)| name.as_str()).collect();
    assert!(names.contains(&"Download"));
    assert!(names.contains(&"DCIM"));
    assert!(names.contains(&"Pictures"));
    assert!(names.contains(&"Music"));
    assert!(root.join("@shared/volume").is_dir());
    assert!(volume.lock().unwrap().is_open());
}

#[test]
fn owner_reads_and_writes_but_a_second_app_is_refused_without_permission() {
    let scratch = Scratch::new();
    let root = scratch.storage_root();
    let volume = SharedStorage::for_session(&root);
    let owner = app("com.example.a");
    let other = app("com.example.b");

    assert_eq!(open(&volume, &owner, "Download/report.txt").unwrap(), 5);
    assert_eq!(read(&volume, &owner, "Download/report.txt").unwrap(), b"hello");

    assert_eq!(read(&volume, &other, "Download/report.txt"), Err(13));
    let listed = volume.lock().unwrap().list(&other, "Download").unwrap();
    assert!(listed.is_empty());
    assert_eq!(open(&volume, &other, "Download/report.txt").map(|_| ()), Err(13));

    let mut manager = other.clone();
    manager.all_files = true;
    assert_eq!(read(&volume, &manager, "Download/report.txt").unwrap(), b"hello");
    let listed = volume.lock().unwrap().list(&manager, "Download").unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, "report.txt");
}

#[test]
fn list_uses_direct_children_and_filters_by_caller() {
    let scratch = Scratch::new();
    let root = scratch.storage_root();
    let volume = SharedStorage::for_session(&root);
    let owner = app("com.example.a");
    let mut other = app("com.example.b");
    other.all_files = true;

    {
        let mut state = volume.lock().unwrap();
        state.mkdir(&owner, "Download/list").unwrap();
        state.mkdir(&owner, "Download/list/sub").unwrap();
    }
    assert_eq!(open(&volume, &owner, "Download/list/a.txt").unwrap(), 5);
    assert_eq!(open(&volume, &owner, "Download/list/sub/deep.txt").unwrap(), 5);
    assert_eq!(open(&volume, &other, "Download/list/b.txt").unwrap(), 5);

    let listed = volume.lock().unwrap().list(&owner, "Download/list").unwrap();
    let names: Vec<&str> = listed.iter().map(|(name, _, _)| name.as_str()).collect();
    assert_eq!(names, ["a.txt", "sub"]);

    let manager = StorageCaller::shell();
    let listed = volume.lock().unwrap().list(&manager, "Download/list").unwrap();
    let names: Vec<&str> = listed.iter().map(|(name, _, _)| name.as_str()).collect();
    assert_eq!(names, ["a.txt", "b.txt", "sub"]);
}

#[test]
fn media_store_insert_then_open_creates_the_file_and_refreshes_the_row() {
    let scratch = Scratch::new();
    let root = scratch.storage_root();
    let volume = SharedStorage::for_session(&root);
    let owner = app("com.example.a");
    let mut viewer = app("com.example.b");
    {
        let mut state = volume.lock().unwrap();
        let mut values = BTreeMap::new();
        values.insert("_display_name".into(), "report.txt".into());
        values.insert("relative_path".into(), "Download/".into());
        state
            .insert_row(&owner, Collection::Downloads, &values)
            .unwrap();
    }
    assert_eq!(
        open(&volume, &owner, "Download/report.txt").map(|_| ()),
        Err(17),
        "a path create on a row without a file is EEXIST, as in insertFileIfNecessaryForFuse"
    );
    {
        let flags = rustix::fs::OFlags::RDWR | rustix::fs::OFlags::CREATE;
        let file = volume.lock().unwrap().open_row("Download/report.txt", flags).unwrap();
        std::io::Write::write_all(&mut std::fs::File::from(file), b"hello").unwrap();
        volume.lock().unwrap().refresh_row("Download/report.txt");
    }
    {
        let mut state = volume.lock().unwrap();
        let rows = state
            .query_rows(&owner, Collection::Downloads, None, &QueryOptions::default())
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].size, 5);
    }
    assert_eq!(
        open(&volume, &viewer, "Download/report.txt").map(|_| ()),
        Err(13)
    );
    viewer.images = true;
    assert_eq!(read(&volume, &viewer, "Download/report.txt"), Err(13));
    viewer.all_files = true;
    assert_eq!(read(&volume, &viewer, "Download/report.txt").unwrap(), b"hello");
    assert_eq!(open(&volume, &viewer, "Download/report.txt").unwrap(), 5);
}

#[test]
fn media_permission_is_checked_by_media_type() {
    let scratch = Scratch::new();
    let root = scratch.storage_root();
    let volume = SharedStorage::for_session(&root);
    let owner = app("com.example.a");
    let mut viewer = app("com.example.b");

    assert_eq!(open(&volume, &owner, "Pictures/pic.jpg").unwrap(), 5);
    assert_eq!(read(&volume, &viewer, "Pictures/pic.jpg"), Err(13));

    viewer.images = true;
    assert_eq!(read(&volume, &viewer, "Pictures/pic.jpg").unwrap(), b"hello");
    viewer.images = false;
    viewer.audio = true;
    assert_eq!(read(&volume, &viewer, "Pictures/pic.jpg"), Err(13));
}

#[test]
fn symlinks_cannot_leave_the_volume() {
    let scratch = Scratch::new();
    let root = scratch.storage_root();
    let volume = SharedStorage::for_session(&root);
    let manager = StorageCaller::shell();

    volume.lock().unwrap().list(&manager, "").unwrap();
    let outside = scratch.0.join("outside.txt");
    std::fs::write(&outside, b"secret").unwrap();
    let volume_dir = root.join("@shared/volume");
    std::os::unix::fs::symlink(&outside, volume_dir.join("Download/escape.txt")).unwrap();
    std::os::unix::fs::symlink(&scratch.0, volume_dir.join("Download/out")).unwrap();

    assert_eq!(read(&volume, &manager, "Download/escape.txt"), Err(2));
    assert_eq!(read(&volume, &manager, "Download/out/outside.txt"), Err(40));
    assert_eq!(std::fs::read(&outside).unwrap(), b"secret");
    assert_eq!(relative("/storage/emulated/0/Download/a.txt").as_deref(), Some("Download/a.txt"));
    assert_eq!(relative("/storage/emulated/0/../etc/passwd"), None);
}

#[test]
fn media_store_insert_query_update_delete_and_observer() {
    let scratch = Scratch::new();
    let root = scratch.storage_root();
    let volume = SharedStorage::for_session(&root);
    let owner = app("com.example.a");
    let other = app("com.example.b");

    {
        let mut state = volume.lock().unwrap();
        state
            .observe("content://media/external/images", true, BinderId(7))
            .then_some(())
            .unwrap();
        let mut values = BTreeMap::new();
        values.insert("_display_name".into(), "photo.jpg".into());
        values.insert("relative_path".into(), "Pictures/".into());
        let id = state
            .insert_row(&owner, Collection::Images, &values)
            .unwrap();
        assert!(id > 0);
        let rows = state
            .query_rows(&owner, Collection::Images, None, &QueryOptions::default())
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].media_type, TYPE_IMAGE);
        assert_eq!(rows[0].owner.as_deref(), Some("com.example.a"));
        assert_eq!(rows[0].relative_path, "Pictures/");

        let none = state
            .query_rows(&other, Collection::Images, None, &QueryOptions::default())
            .unwrap();
        assert!(none.is_empty());

        let mut viewer = other.clone();
        viewer.images = true;
        let rows = state
            .query_rows(&viewer, Collection::Images, None, &QueryOptions::default())
            .unwrap();
        assert_eq!(rows.len(), 1);

        let notifications = state.take_notifications();
        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].0, BinderId(7));
        assert!(notifications[0]
            .1
            .iter()
            .any(|uri| uri.ends_with("/images")));

        let mut pending = BTreeMap::new();
        pending.insert("is_pending".into(), "1".into());
        assert_eq!(
            state
                .update_rows(&owner, Collection::Images, Some(id), &QueryOptions::default(), &pending)
                .unwrap(),
            1
        );
        assert!(state
            .query_rows(&owner, Collection::Images, None, &QueryOptions::default())
            .unwrap()[0]
            .pending);
        assert_eq!(
            state.query_rows(&other, Collection::Images, None, &QueryOptions::default()).unwrap().len(),
            0
        );

        assert_eq!(
            state
                .delete_rows(&owner, Collection::Images, Some(id), &QueryOptions::default())
                .unwrap(),
            1
        );
        assert!(state
            .query_rows(&owner, Collection::Images, None, &QueryOptions::default())
            .unwrap()
            .is_empty());
    }
}

#[test]
fn query_selection_sort_and_unsupported_column_errors() {
    let scratch = Scratch::new();
    let root = scratch.storage_root();
    let volume = SharedStorage::for_session(&root);
    let owner = app("com.example.a");
    let mut state = volume.lock().unwrap();

    for (name, folder) in [("b.jpg", "Pictures/"), ("a.jpg", "Pictures/")] {
        let mut values: Values = BTreeMap::new();
        values.insert("_display_name".into(), name.into());
        values.insert("relative_path".into(), folder.into());
        state
            .insert_row(&owner, Collection::Images, &values)
            .unwrap();
    }
    let options = QueryOptions {
        selection: Some("_display_name = ?".into()),
        selection_args: vec!["a.jpg".into()],
        sort: Some("_display_name".into()),
        ..QueryOptions::default()
    };
    let rows = state
        .query_rows(&owner, Collection::Images, None, &options)
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].display_name, "a.jpg");

    let bad_order = QueryOptions {
        sort: Some("secret".into()),
        ..QueryOptions::default()
    };
    assert!(state
        .query_rows(&owner, Collection::Images, None, &bad_order)
        .is_err());
    let bad_selection = QueryOptions {
        selection: Some("secret = ?".into()),
        selection_args: vec!["1".into()],
        ..QueryOptions::default()
    };
    assert!(state
        .query_rows(&owner, Collection::Images, None, &bad_selection)
        .is_err());

    let mut wrong_collection: Values = BTreeMap::new();
    wrong_collection.insert("_display_name".into(), "sound.jpg".into());
    wrong_collection.insert("relative_path".into(), "Music/".into());
    wrong_collection.insert("mime_type".into(), "audio/mpeg".into());
    assert!(state
        .insert_row(&owner, Collection::Images, &wrong_collection)
        .is_err());
}
