use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use raydo_parcel::BinderId;
use rustix::fs::OFlags;

use super::index::{Collection, QueryOptions, Values, TYPE_IMAGE};
use super::paths::relative;
use super::{
    MatchTrashed, SharedStorage, StorageCaller, NOTIFY_DELETE, NOTIFY_INSERT, NOTIFY_UPDATE,
};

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
            .any(|uri| uri.ends_with(&format!("/images/media/{id}"))));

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

const PENDING_DAYS: i64 = 7 * 24 * 60 * 60;

fn values(pairs: &[(&str, &str)]) -> Values {
    pairs
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

/// Insert a Downloads row and write its file.
fn insert(volume: &Arc<Mutex<SharedStorage>>, caller: &StorageCaller, name: &str, body: &[u8]) -> i64 {
    let mut state = volume.lock().unwrap();
    let id = state
        .insert_row(caller, Collection::Downloads, &values(&[("_display_name", name)]))
        .unwrap();
    let rel = row(&mut state, id).rel;
    let file = state.open_row(&rel, OFlags::WRONLY | OFlags::CREATE).unwrap();
    std::io::Write::write_all(&mut std::fs::File::from(file), body).unwrap();
    id
}

fn row(state: &mut SharedStorage, id: i64) -> super::Row {
    let rows = state.all_rows().unwrap();
    rows.into_iter().find(|row| row.id == id).unwrap()
}

fn update(
    volume: &Arc<Mutex<SharedStorage>>,
    caller: &StorageCaller,
    collection: Collection,
    id: i64,
    pairs: &[(&str, &str)],
) -> Result<super::Row, super::StorageError> {
    let mut state = volume.lock().unwrap();
    let options = QueryOptions::default();
    state.update_rows(caller, collection, Some(id), &options, &values(pairs))?;
    Ok(row(&mut state, id))
}

fn on_disk(scratch: &Scratch, rel: &str) -> Option<Vec<u8>> {
    std::fs::read(scratch.storage_root().join("@shared/volume").join(rel)).ok()
}

#[test]
fn one_update_with_a_name_and_a_directory_moves_the_file_once() {
    let scratch = Scratch::new();
    let volume = SharedStorage::for_session(&scratch.storage_root());
    let owner = app("com.example.a");
    let id = insert(&volume, &owner, "before.txt", b"body");
    let moved = update(
        &volume,
        &owner,
        Collection::Downloads,
        id,
        &[("_display_name", "after.txt"), ("relative_path", "Download/moved/")],
    )
    .unwrap();
    assert_eq!(moved.rel, "Download/moved/after.txt");
    assert_eq!((moved.display_name.as_str(), moved.relative_path.as_str()), ("after.txt", "Download/moved/"));
    assert_eq!(moved.size, 4);
    assert_eq!(on_disk(&scratch, "Download/moved/after.txt").unwrap(), b"body");
    assert_eq!(on_disk(&scratch, "Download/before.txt"), None);
    assert_eq!(on_disk(&scratch, "Download/after.txt"), None);
}

#[test]
fn a_media_store_rename_to_a_used_name_never_replaces_the_file() {
    let scratch = Scratch::new();
    let volume = SharedStorage::for_session(&scratch.storage_root());
    let (owner, other) = (app("com.example.a"), app("com.example.b"));
    assert_eq!(open(&volume, &other, "Download/used.txt").unwrap(), 5);
    let id = insert(&volume, &owner, "mine.txt", b"mine");
    for (name, expected) in [
        ("used.txt", "Download/used (1).txt"),
        ("USED.txt", "Download/USED (2).txt"),
        ("free.txt", "Download/free.txt"),
    ] {
        let rename = [("_display_name", name)];
        let moved = update(&volume, &owner, Collection::Downloads, id, &rename).unwrap();
        assert_eq!(moved.rel, expected);
        assert_eq!(on_disk(&scratch, expected).unwrap(), b"mine");
        assert_eq!(on_disk(&scratch, "Download/used.txt").unwrap(), b"hello");
    }
}

#[test]
fn a_failed_move_leaves_the_file_and_the_row_as_they_were() {
    let scratch = Scratch::new();
    let volume = SharedStorage::for_session(&scratch.storage_root());
    let owner = app("com.example.a");
    let id = insert(&volume, &owner, "mine.txt", b"mine");
    insert(&volume, &owner, "blocker.txt", b"block");
    for (directory, name) in [("Download/blocker.txt/", "x.txt"), ("Music/", "x.txt")] {
        let pairs = [("_display_name", name), ("relative_path", directory)];
        assert!(update(&volume, &owner, Collection::Downloads, id, &pairs).is_err());
        assert_eq!(row(&mut volume.lock().unwrap(), id).rel, "Download/mine.txt");
        assert_eq!(on_disk(&scratch, "Download/mine.txt").unwrap(), b"mine");
    }

    let mut state = volume.lock().unwrap();
    let refused = state.relocate("Download/mine.txt", "Download/blocker.txt", false, |state| {
        state.move_row(id, "Download/other.txt", "text/plain")
    });
    assert_eq!(refused, Err(17));
    assert_eq!(row(&mut state, id).rel, "Download/mine.txt", "the row rolls back");
    let refused = state.relocate("Download/mine.txt", "Download/other.txt", false, |_| Err(5));
    assert_eq!(refused, Err(5));
    assert_eq!(on_disk(&scratch, "Download/mine.txt").unwrap(), b"mine", "the file stays");
    assert_eq!(on_disk(&scratch, "Download/other.txt"), None);
}

#[test]
fn a_name_held_by_a_row_without_a_file_follows_the_target_sdk() {
    let scratch = Scratch::new();
    let volume = SharedStorage::for_session(&scratch.storage_root());
    let owner = app("com.example.a");
    let id = insert(&volume, &owner, "mine.txt", b"mine");
    let held = volume
        .lock()
        .unwrap()
        .insert_row(&owner, Collection::Downloads, &values(&[("_display_name", "held.txt")]))
        .unwrap();
    let rename = [("_display_name", "held.txt")];
    let error = update(&volume, &owner, Collection::Downloads, id, &rename).unwrap_err();
    assert_eq!(error.code, super::CONSTRAINT);
    assert_eq!(on_disk(&scratch, "Download/mine.txt").unwrap(), b"mine");

    let mut old = owner.clone();
    old.target_sdk = 29;
    let moved = update(&volume, &old, Collection::Downloads, id, &rename).unwrap();
    assert_eq!(moved.rel, "Download/held.txt");
    let rows = volume.lock().unwrap().all_rows().unwrap();
    assert!(rows.iter().all(|row| row.id != held), "the row without a file is replaced");
}

#[test]
fn a_pending_or_trashed_file_does_not_use_its_name() {
    let scratch = Scratch::new();
    let volume = SharedStorage::for_session(&scratch.storage_root());
    let (owner, other) = (app("com.example.a"), app("com.example.b"));
    let pending = [("_display_name", "same.txt"), ("is_pending", "1")];
    let theirs = {
        let mut state = volume.lock().unwrap();
        state.insert_row(&other, Collection::Downloads, &values(&pending)).unwrap()
    };
    let first = row(&mut volume.lock().unwrap(), theirs);
    assert!(first.pending && first.rel.starts_with("Download/.pending-"), "{}", first.rel);
    assert_eq!(first.display_name, "same.txt");
    let mine = insert(&volume, &owner, "same.txt", b"mine");
    assert_eq!(row(&mut volume.lock().unwrap(), mine).rel, "Download/same.txt");
    let publish = [("is_pending", "0")];
    let theirs = update(&volume, &other, Collection::Downloads, theirs, &publish).unwrap();
    assert!(!theirs.pending);
    assert_eq!(theirs.rel, "Download/same (1).txt");
    assert_eq!(on_disk(&scratch, "Download/same.txt").unwrap(), b"mine");
    let own = insert(&volume, &owner, "own.txt", b"own");
    let named = update(&volume, &owner, Collection::Downloads, own, &[("_display_name", "b.txt")]);
    assert_eq!(named.unwrap().rel, "Download/b.txt");

    let trash = [("is_trashed", "1")];
    let trashed = update(&volume, &owner, Collection::Downloads, own, &trash).unwrap();
    assert!(trashed.trashed() && !trashed.pending);
    assert!(trashed.rel.starts_with("Download/.trashed-"), "{}", trashed.rel);
    assert_eq!(on_disk(&scratch, &trashed.rel).unwrap(), b"own");
    let again = insert(&volume, &owner, "b.txt", b"again");
    assert_eq!(row(&mut volume.lock().unwrap(), again).rel, "Download/b.txt");
    let count = |match_trashed| {
        let options = QueryOptions {
            match_trashed,
            ..QueryOptions::default()
        };
        let mut state = volume.lock().unwrap();
        let rows = state.query_rows(&owner, Collection::Downloads, None, &options).unwrap();
        rows.iter().filter(|row| row.display_name == "b.txt").count()
    };
    assert_eq!(count(MatchTrashed::Exclude), 1);
    assert_eq!(count(MatchTrashed::Include), 2);
    assert_eq!(count(MatchTrashed::Only), 1);

    let back = update(&volume, &owner, Collection::Downloads, own, &[("is_trashed", "0")]).unwrap();
    assert_eq!(back.rel, "Download/b (1).txt");
    assert_eq!(on_disk(&scratch, "Download/b.txt").unwrap(), b"again");
}

#[test]
fn a_rename_keeps_the_expiry_of_a_pending_file() {
    let scratch = Scratch::new();
    let volume = SharedStorage::for_session(&scratch.storage_root());
    let owner = app("com.example.a");
    let id = {
        let mut state = volume.lock().unwrap();
        let pending = [("_display_name", "a.txt"), ("is_pending", "1")];
        state.insert_row(&owner, Collection::Downloads, &values(&pending)).unwrap()
    };
    let before = row(&mut volume.lock().unwrap(), id);
    let after = update(&volume, &owner, Collection::Downloads, id, &[("_display_name", "b.txt")]);
    let after = after.unwrap();
    assert!(after.pending);
    assert_eq!(before.rel.replace("-a.txt", "-b.txt"), after.rel);
    assert_eq!(before.column("date_expires"), after.column("date_expires"));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let raydo_sqlite::SqlValue::Integer(expires) = after.column("date_expires") else {
        panic!("no date_expires");
    };
    assert!((expires - now - PENDING_DAYS).abs() < 60);
}

#[test]
fn names_follow_the_mime_type_and_the_camera_pattern() {
    let scratch = Scratch::new();
    let volume = SharedStorage::for_session(&scratch.storage_root());
    let (owner, other) = (app("com.example.a"), app("com.example.b"));
    for name in ["ABCD0001.jpg", "IMG_20190102_030405.jpg"] {
        open(&volume, &other, &format!("DCIM/{name}")).unwrap();
    }
    open(&volume, &owner, "Pictures/mine.jpg").unwrap();
    let id = volume.lock().unwrap().all_rows().unwrap().last().unwrap().id;
    for (name, expected) in [
        ("ABCD0001.jpg", "DCIM/ABCD0002.jpg"),
        ("IMG_20190102_030405.jpg", "DCIM/IMG_20190102_030405~2.jpg"),
        ("photo.png", "DCIM/photo.png.jpg"),
        (".hidden.jpg", "DCIM/_.hidden.jpg"),
        ("a/b:c.jpg", "DCIM/a_b_c.jpg"),
    ] {
        let pairs = [("_display_name", name), ("relative_path", "DCIM/")];
        let moved = update(&volume, &owner, Collection::Images, id, &pairs).unwrap();
        assert_eq!(moved.rel, expected);
    }
    let up = [("relative_path", "DCIM/../../..")];
    let moved = update(&volume, &owner, Collection::Images, id, &up).unwrap();
    assert_eq!(moved.rel, "DCIM/_../_../_../a_b_c.jpg");
}

#[test]
fn a_file_moves_only_into_the_media_directory_of_its_app() {
    let scratch = Scratch::new();
    let volume = SharedStorage::for_session(&scratch.storage_root());
    let owner = app("com.example.a");
    let id = insert(&volume, &owner, "mine.txt", b"mine");
    let place = |directory: &str| {
        update(&volume, &owner, Collection::Files, id, &[("relative_path", directory)])
    };
    assert!(place("Android/media/com.example.b/").is_err());
    assert!(place("Android/data/com.example.a/").is_err());
    let own = place("Android/media/com.example.a/").unwrap();
    assert_eq!(own.rel, "Android/media/com.example.a/mine.txt");
    let mut state = volume.lock().unwrap();
    let options = QueryOptions::default();
    let name = values(&[("_display_name", "x.txt")]);
    assert!(state.update_rows(&owner, Collection::Files, None, &options, &name).is_err());
}

#[test]
fn a_rename_by_path_replaces_only_a_file_that_the_caller_may_write() {
    let scratch = Scratch::new();
    let volume = SharedStorage::for_session(&scratch.storage_root());
    let (owner, other) = (app("com.example.a"), app("com.example.b"));
    open(&volume, &other, "Download/other.txt").unwrap();
    let directory = scratch.storage_root().join("@shared/volume/Download");
    std::fs::write(directory.join("unknown.txt"), b"unknown").unwrap();
    insert(&volume, &owner, "mine.txt", b"mine");
    insert(&volume, &owner, "second.txt", b"second");
    let rename = |caller: &StorageCaller, from: &str, to: &str| {
        let (from, to) = (format!("Download/{from}"), format!("Download/{to}"));
        volume.lock().unwrap().rename(caller, &from, &to)
    };
    for target in ["other.txt", "OTHER.txt", "unknown.txt"] {
        assert_eq!(rename(&owner, "mine.txt", target), Err(1), "{target}");
    }
    assert_eq!(on_disk(&scratch, "Download/other.txt").unwrap(), b"hello");
    assert_eq!(on_disk(&scratch, "Download/unknown.txt").unwrap(), b"unknown");
    assert_eq!(on_disk(&scratch, "Download/mine.txt").unwrap(), b"mine");

    assert_eq!(rename(&owner, "mine.txt", "MINE.txt"), Ok(()));
    assert_eq!(rename(&owner, "MINE.txt", "second.txt"), Ok(()));
    assert_eq!(on_disk(&scratch, "Download/second.txt").unwrap(), b"mine");
    let mut manager = owner.clone();
    manager.all_files = true;
    assert_eq!(rename(&manager, "second.txt", "other.txt"), Ok(()));
    assert_eq!(on_disk(&scratch, "Download/other.txt").unwrap(), b"mine");
    let rows = volume.lock().unwrap().all_rows().unwrap();
    let names: Vec<&str> = rows.iter().map(|row| row.rel.as_str()).collect();
    assert_eq!(names, ["Download/other.txt"]);
    assert_eq!(rows[0].owner.as_deref(), Some("com.example.a"));
}

#[test]
fn an_insert_with_a_raw_path_cannot_take_a_file() {
    let scratch = Scratch::new();
    let volume = SharedStorage::for_session(&scratch.storage_root());
    let owner = app("com.example.a");
    volume.lock().unwrap().volume().unwrap();
    let directory = scratch.storage_root().join("@shared/volume/Download");
    std::fs::write(directory.join("unknown.txt"), b"unknown").unwrap();
    let raw = values(&[("_data", "/storage/emulated/0/Download/unknown.txt")]);
    let insert = |caller: &StorageCaller| {
        let mut state = volume.lock().unwrap();
        let id = state.insert_row(caller, Collection::Downloads, &raw)?;
        Ok::<_, super::StorageError>(row(&mut state, id).rel)
    };
    assert!(insert(&owner).is_err());
    let mut old = owner.clone();
    old.target_sdk = 33;
    let rel = insert(&old).unwrap();
    assert!(rel.starts_with("Download/") && rel != "Download/unknown.txt", "{rel}");
    let mut manager = owner.clone();
    manager.all_files = true;
    assert_eq!(insert(&manager).unwrap(), "Download/unknown.txt");
}

#[test]
fn a_delete_that_fails_keeps_the_row() {
    let scratch = Scratch::new();
    let volume = SharedStorage::for_session(&scratch.storage_root());
    let owner = app("com.example.a");
    let mut state = volume.lock().unwrap();
    let name = values(&[("_display_name", "busy.txt")]);
    let id = state.insert_row(&owner, Collection::Downloads, &name).unwrap();
    let path = scratch.storage_root().join("@shared/volume/Download/busy.txt");
    std::fs::create_dir(&path).unwrap();
    let options = QueryOptions::default();
    assert!(state.delete_rows(&owner, Collection::Downloads, Some(id), &options).is_err());
    assert_eq!(row(&mut state, id).rel, "Download/busy.txt");
    std::fs::remove_dir(&path).unwrap();
    assert_eq!(state.delete_rows(&owner, Collection::Downloads, Some(id), &options).unwrap(), 1);
}

#[test]
fn an_update_notifies_the_observers_of_the_row() {
    let scratch = Scratch::new();
    let volume = SharedStorage::for_session(&scratch.storage_root());
    let owner = app("com.example.a");
    let mut state = volume.lock().unwrap();
    for (uri, descendants, binder) in [
        ("content://media/external/images/media", true, 1),
        ("content://media/external/images/media", false, 2),
        ("content://media/external/file", true, 3),
        ("content://media/external/audio/media", true, 4),
    ] {
        assert!(state.observe(uri, descendants, BinderId(binder)));
    }
    let pending = values(&[("_display_name", "a.jpg"), ("is_pending", "1")]);
    let id = state.insert_row(&owner, Collection::Images, &pending).unwrap();
    let image = vec![format!("content://media/external/images/media/{id}")];
    let file = vec![format!("content://media/external/file/{id}")];
    let sent = |flags: i32| {
        vec![(BinderId(1), image.clone(), flags | 1), (BinderId(3), file.clone(), flags | 1)]
    };
    assert_eq!(state.take_notifications(), sent(NOTIFY_INSERT));
    let options = QueryOptions::default();
    for change in [("is_pending", "0"), ("_display_name", "b.jpg"), ("relative_path", "DCIM/")] {
        let change = values(&[change]);
        assert_eq!(
            state.update_rows(&owner, Collection::Images, Some(id), &options, &change).unwrap(),
            1
        );
        assert_eq!(state.take_notifications(), sent(NOTIFY_UPDATE), "{change:?}");
    }
    let wrong = values(&[("relative_path", "Music/")]);
    assert!(state.update_rows(&owner, Collection::Images, Some(id), &options, &wrong).is_err());
    assert!(!state.has_changes(), "a refused update sends nothing");
    state.rename(&owner, "DCIM/b.jpg", "DCIM/c.jpg").unwrap_err();
    state.delete_rows(&owner, Collection::Images, Some(id), &options).unwrap();
    assert_eq!(state.take_notifications(), sent(NOTIFY_DELETE));
}
