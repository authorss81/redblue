//! Adversarial boundary tests for the two filesystems and the `path` helpers.
//!
//! `src/vfs.rs` documents one promise: the native filesystem and the
//! playground's in-memory map are the *same* filesystem seen through two
//! transports, so "the two builds' filesystem agrees by construction". A path
//! the disk refuses must be refused by the map too, or a program that runs in
//! the playground runs on a host with inputs the host never allowed.
//!
//! These tests are that promise, exercised with the inputs an attacker picks
//! rather than the ones a program writes: a NUL byte in a path, a `..` that
//! climbs out of its root, a path with a space in it, and the empty path.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use redblue::vfs::{memory, rooted};

/// The playground filesystem is one process-wide map, so two of these tests
/// running at once would clear each other's fixtures. The lock makes the suite
/// deterministic: each test sees an empty filesystem of its own.
static STORE_LOCK: Mutex<()> = Mutex::new(());

/// Empties the store and holds the lock for as long as the returned guard lives.
fn fresh() -> MutexGuard<'static, ()> {
    let guard = STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    memory::clear();
    guard
}

#[test]
fn edge_a_nul_byte_in_a_path_is_refused_by_both_filesystems() {
    let _guard = fresh();
    // The native side is `std::fs`, so this is the answer a real host gives.
    let native = std::fs::write("phase174\0nul.txt", b"x")
        .expect_err("a NUL byte cannot appear in a native path");
    assert_eq!(
        native.kind(),
        std::io::ErrorKind::InvalidInput,
        "a NUL byte is an invalid input, not a missing file: {native}"
    );

    // The playground's map is the same filesystem, so it must refuse it too.
    let playground = memory::write("phase174\0nul.txt", "x")
        .expect_err("a NUL byte must not be stored in the playground filesystem");
    assert_eq!(
        playground.kind(),
        native.kind(),
        "the two filesystems must refuse a NUL path for the same reason: {playground} vs {native}"
    );
    #[cfg(unix)]
    assert_eq!(
        playground.to_string(),
        native.to_string(),
        "a program that reads the message must read the same sentence in both builds"
    );
    #[cfg(windows)]
    assert!(
        playground.to_string().contains("NUL") && native.to_string().contains("NUL"),
        "both builds must refuse a NUL byte in the path: {playground} vs {native}"
    );
    assert!(
        !memory::exists("phase174\0nul.txt"),
        "a path that cannot be written cannot exist"
    );
}

#[test]
fn edge_every_filesystem_operation_refuses_a_nul_path() {
    let _guard = fresh();
    memory::write("present.txt", "here").expect("the fixture file is writable");
    let nul = "present.txt\0trailing";

    // Each entry point is its own door into the store, so each is asked
    // separately: a guard added to one and forgotten in another would let a
    // program write a file it could never read back by the same name.
    for (what, error) in [
        ("read", memory::read_to_string(nul).expect_err("read")),
        (
            "read_bytes",
            memory::read_bytes(nul).expect_err("read_bytes"),
        ),
        (
            "read_bytes_bounded",
            memory::read_bytes_bounded(nul, 8).expect_err("read_bytes_bounded"),
        ),
        (
            "write_bytes",
            memory::write_bytes(nul, b"x").expect_err("write_bytes"),
        ),
        (
            "create_exclusive",
            memory::create_exclusive(nul, b"x").expect_err("create_exclusive"),
        ),
        ("append", memory::append(nul, "x").expect_err("append")),
        ("remove", memory::remove_file(nul).expect_err("remove")),
        (
            "copy source",
            memory::copy(nul, "target.txt").expect_err("copy source"),
        ),
        (
            "copy target",
            memory::copy("present.txt", nul).expect_err("copy target"),
        ),
        (
            "rename source",
            memory::rename(nul, "target.txt").expect_err("rename source"),
        ),
        (
            "rename target",
            memory::rename("present.txt", nul).expect_err("rename target"),
        ),
        ("list", memory::read_dir(nul).expect_err("list")),
    ] {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::InvalidInput,
            "memory::{what} must refuse a NUL path as invalid input, got {error}"
        );
        assert!(
            error.to_string().contains("NUL"),
            "memory::{what} must name the byte it refused, got {error}"
        );
    }

    // The two questions that answer `false` rather than an error do the same
    // thing a native `Path::exists`/`is_file` does with an unopenable path.
    assert!(
        !memory::exists(nul),
        "a NUL path names nothing, so it does not exist"
    );
    assert!(
        !memory::is_file(nul),
        "a NUL path names nothing, so it is not a file"
    );

    // The fixture is untouched: a refused write must not have landed anywhere.
    assert_eq!(
        memory::read_to_string("present.txt").expect("the fixture is still there"),
        "here",
        "a refused NUL write must not have written the fixture's name"
    );
    assert!(
        !memory::read_dir(".")
            .expect("the working directory lists")
            .is_empty(),
        "the fixture is the only file, and it must still be listed"
    );
}

#[test]
fn edge_a_parent_escape_out_of_the_root_names_nothing() {
    let _guard = fresh();
    memory::write("data/x.txt", "x").expect("the fixture file is writable");

    // A leading `..` has no parent to fold into in a flat map, so the path
    // names nothing at all rather than a literal key no listing would show.
    for escaping in ["../secret.txt", "../../secret.txt", "data/../../secret.txt"] {
        let error = memory::read_to_string(escaping)
            .expect_err("a path that climbs out of the root names no file");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "`{escaping}` must be NotFound rather than a new file, got {error}"
        );
        assert!(
            !memory::exists(escaping),
            "`{escaping}` must not exist: nothing may be reached above the root"
        );
        let write =
            memory::write(escaping, "leaked").expect_err("a write may not create an escaping path");
        assert_eq!(
            write.kind(),
            std::io::ErrorKind::NotFound,
            "`{escaping}` must not be writable either, got {write}"
        );
    }

    // A `..` that stays inside the root still folds, so refusing the escape
    // did not refuse the ordinary case.
    assert_eq!(
        memory::read_to_string("data/../data/x.txt").expect("an in-root `..` folds"),
        "x",
        "`data/../data/x.txt` is the same file as `data/x.txt`"
    );
    let directory = memory::read_to_string("data/../data").expect_err("a directory is not a file");
    assert_eq!(
        directory.kind(),
        std::io::ErrorKind::IsADirectory,
        "`data/../data` is the directory, so reading it is IsADirectory, got {directory}"
    );

    // An absolute path cannot climb above its own root: `/..` is `/`.
    let above_root =
        memory::read_to_string("/../x.txt").expect_err("`/../x.txt` is `/x.txt`, which is missing");
    assert_eq!(
        above_root.kind(),
        std::io::ErrorKind::NotFound,
        "an absolute `..` may not climb above the root, got {above_root}"
    );
}

#[test]
fn edge_a_parent_escape_through_a_file_is_not_a_directory() {
    let _guard = fresh();
    memory::write("note.txt", "text").expect("the fixture file is writable");

    // A native lookup walks each component, so `file.txt/..` is NotADirectory
    // rather than the file's parent: folding it lexically would hide the fact
    // that the component it climbs out of is not a directory.
    let error = memory::read_to_string("note.txt/../note.txt")
        .expect_err("a file is not a directory, so `..` cannot climb out of it");
    assert_eq!(
        error.kind(),
        std::io::ErrorKind::NotADirectory,
        "climbing out of a file must be NotADirectory, got {error}"
    );

    // Climbing out of a directory that is not there is NotFound, not a silent
    // fold onto the current directory.
    let error = memory::read_to_string("missing/../note.txt")
        .expect_err("there is no `missing` directory to climb out of");
    assert_eq!(
        error.kind(),
        std::io::ErrorKind::NotFound,
        "climbing out of a missing directory must be NotFound, got {error}"
    );
}

#[test]
fn edge_a_path_with_a_space_round_trips_unchanged() {
    let _guard = fresh();
    let spaced = "my notes/today's plan.txt";

    memory::write(spaced, "a plan").expect("a space is an ordinary filename character");
    assert!(
        memory::exists(spaced),
        "a path with a space must exist once it has been written"
    );
    assert_eq!(
        memory::read_to_string(spaced).expect("the spaced path reads back"),
        "a plan",
        "the content must come back from the path it was written to"
    );
    assert_eq!(
        memory::read_dir("my notes").expect("the spaced directory lists"),
        vec!["today's plan.txt".to_string()],
        "the listing must name the file exactly, spaces and apostrophe included"
    );

    // The space is data, not a separator: the unspaced spelling is a different
    // file and must not resolve to this one.
    assert!(
        !memory::exists("mynotes/today'splan.txt"),
        "removing the spaces must not find the file they belong to"
    );

    memory::remove_file(spaced).expect("the spaced path removes");
    assert!(!memory::exists(spaced), "a removed spaced path is gone");
}

#[test]
fn edge_the_empty_path_names_nothing_in_either_filesystem() {
    let _guard = fresh();
    // The native answer is the reference: an empty path is not a file.
    let native = std::fs::write("", b"x").expect_err("an empty path names no file");
    assert_eq!(
        native.kind(),
        std::io::ErrorKind::NotFound,
        "an empty path is NotFound on a native host, got {native}"
    );

    for (what, error) in [
        ("read", memory::read_to_string("").expect_err("read")),
        ("write", memory::write("", "x").expect_err("write")),
        (
            "read_bytes",
            memory::read_bytes("").expect_err("read_bytes"),
        ),
        ("remove", memory::remove_file("").expect_err("remove")),
        ("list", memory::read_dir("").expect_err("list")),
        ("append", memory::append("", "x").expect_err("append")),
    ] {
        assert_eq!(
            error.kind(),
            native.kind(),
            "memory::{what} must answer an empty path the way the host does, got {error}"
        );
    }
    assert!(
        !memory::exists(""),
        "an empty path names nothing, so it does not exist"
    );
    assert!(
        !memory::is_file(""),
        "an empty path names nothing, so it is not a file"
    );
}

#[test]
fn edge_a_unicode_path_round_trips_as_one_key() {
    let _guard = fresh();
    let unicode = "笔记/\u{0444}\u{0430}\u{0439}\u{043b}.txt";
    memory::write(unicode, "\u{1f389}").expect("a unicode path is an ordinary path");
    assert_eq!(
        memory::read_to_string(unicode).expect("the unicode path reads back"),
        "\u{1f389}",
        "a unicode path must name the same file it was written as"
    );
    assert_eq!(
        memory::read_dir("笔记").expect("the unicode directory lists"),
        vec!["\u{0444}\u{0430}\u{0439}\u{043b}.txt".to_string()],
        "the listing must name the file by its own characters"
    );
    // A truncated spelling is a different key, not a near miss that finds the
    // file: slicing UTF-8 at a character boundary must not alias.
    assert!(
        !memory::exists("笔/\u{0444}\u{0430}\u{0439}\u{043b}.txt"),
        "a truncated multi-byte character must not find the file"
    );
}

#[test]
fn edge_a_backslash_is_a_filename_character_in_the_playground() {
    let _guard = fresh();
    // The playground filesystem follows POSIX: only `/` separates components,
    // and `path.join` deliberately leaves a backslash alone there. Splitting on
    // it would list a file called `a\b.txt` as the directory `a`.
    memory::write("a\\b.txt", "one file").expect("a backslash is a filename character");
    assert_eq!(
        memory::read_dir(".").expect("the working directory lists"),
        vec!["a\\b.txt".to_string()],
        "a backslash must not split the name into a directory and a file"
    );
    assert!(
        !memory::exists("a"),
        "a backslash must not create the directory it would split into"
    );
    assert_eq!(
        memory::read_to_string("a\\b.txt").expect("the backslashed name reads back"),
        "one file",
        "the file must be reachable by the exact name it was written as"
    );
}

#[test]
fn edge_rooted_preserves_a_backslash_filename_on_posix() {
    // A root is joined to a relative path with the host's separator rules. On
    // POSIX a backslash is an ordinary filename character, so joining must not
    // rewrite it into a directory separator; on Windows it is a separator and
    // the joined path is spelled with `/` so the playground map agrees.
    #[cfg(unix)]
    {
        assert_eq!(
            rooted(Path::new("subdir"), "a\\b.rb"),
            "subdir/a\\b.rb",
            "on POSIX a backslash in a relative path is part of the filename"
        );
        assert_eq!(
            rooted(Path::new("a\\b"), "c.rb"),
            "a\\b/c.rb",
            "on POSIX a backslash in the root is part of its filename too"
        );
    }
    #[cfg(windows)]
    {
        assert_eq!(
            rooted(Path::new("subdir"), "a\\b.rb"),
            "subdir/a/b.rb",
            "on Windows a backslash is a separator and the VFS spells it with `/`"
        );
        assert_eq!(
            rooted(Path::new("."), ".\\a\\b.rb"),
            "a/b.rb",
            "a rootless Windows path normalizes its separators and strips `./` too"
        );
    }
    // Unconditional on every target (including ones where neither `unix` nor
    // `windows` is set, e.g. wasm32), so the test never passes vacuously.
    assert_eq!(
        rooted(Path::new("subdir"), "a/b.rb"),
        "subdir/a/b.rb",
        "a slash-separated relative path joins under any host separator"
    );
    assert_eq!(
        rooted(Path::new(""), "./a/b.rb"),
        "a/b.rb",
        "a rootless slash path strips `./` without rewriting its separators"
    );
}

#[test]
fn edge_rooted_and_the_memory_filesystem_agree_on_a_backslash_filename() {
    let _guard = fresh();
    // Unconditional on every target: `rooted` and the in-memory filesystem
    // must agree on a plain slash path, and an unwritten path must fail.
    memory::write("subdir/plain.rb", "plain").expect("a slash path is writable on every host");
    let slash_resolved = rooted(Path::new("subdir"), "plain.rb");
    assert_eq!(
        slash_resolved, "subdir/plain.rb",
        "the joined slash path spells the VFS key on every host"
    );
    assert_eq!(
        memory::read_to_string(&slash_resolved)
            .expect("the rooted slash path reads the stored file"),
        "plain",
        "the path rooted() returns must be the path memory::write stored"
    );
    let absent = memory::read_to_string("subdir/absent.rb")
        .expect_err("an unwritten slash path names no file on any host");
    assert_eq!(
        absent.kind(),
        std::io::ErrorKind::NotFound,
        "a missing VFS key must be NotFound: {absent}"
    );
    #[cfg(unix)]
    {
        memory::write("subdir/a\\b.rb", "content").expect("the POSIX filename is writable");
        let resolved = rooted(Path::new("subdir"), "a\\b.rb");
        assert_eq!(
            memory::read_to_string(&resolved).expect("the rooted path reaches the stored file"),
            "content",
            "the path the import search asks for must be the path files.write stored"
        );
        // Failure assertion: splitting on the backslash invents a directory
        // separator the POSIX filesystem never had, so the split path is absent.
        assert_ne!(
            resolved, "subdir/a/b.rb",
            "the joined path must not split a POSIX backslash filename"
        );
        let split = memory::read_to_string("subdir/a/b.rb")
            .expect_err("the split path names no file in the POSIX filesystem");
        assert_eq!(
            split.kind(),
            std::io::ErrorKind::NotFound,
            "the mangled path must be NotFound, not an alias for the real file: {split}"
        );
    }
    #[cfg(windows)]
    {
        memory::write("subdir/a/b.rb", "content").expect("the Windows-spelled path is writable");
        let resolved = rooted(Path::new("subdir"), "a\\b.rb");
        assert_eq!(
            resolved, "subdir/a/b.rb",
            "the manifest search reaches the VFS key by the same slash spelling"
        );
        assert_eq!(
            memory::read_to_string(&resolved).expect("the VFS key reads back"),
            "content",
            "the rooted path must reach the stored file, not a hard-coded literal"
        );
    }
}

#[test]
fn edge_rooted_keeps_empty_and_dot_roots_consistent_with_joined_roots() {
    // Both rootless shapes (`""` and `"."`) and a real root must agree on the
    // filename characters they preserve and the leading `./` they strip.
    #[cfg(unix)]
    {
        assert_eq!(
            rooted(Path::new(""), "./a\\b.rb"),
            "a\\b.rb",
            "an empty root strips `./` without rewriting a POSIX backslash"
        );
        assert_eq!(
            rooted(Path::new("."), "./a\\b.rb"),
            "a\\b.rb",
            "the working directory strips `./` without rewriting a POSIX backslash"
        );
        assert_eq!(
            rooted(Path::new("subdir"), "./a\\b.rb"),
            "subdir/a\\b.rb",
            "a non-empty root agrees with the rootless shapes on the backslash"
        );
    }
    assert_eq!(
        rooted(Path::new(""), "modules/Fixture.rb"),
        "modules/Fixture.rb"
    );
    assert_eq!(
        rooted(Path::new("."), "modules/Fixture.rb"),
        "modules/Fixture.rb"
    );
    assert_eq!(
        rooted(Path::new("subdir"), "modules/Fixture.rb"),
        "subdir/modules/Fixture.rb"
    );
    // Empty relative path: an empty root answers the empty path, while a real
    // root keeps `Path::join("")`'s trailing-separator spelling (the in-memory
    // filesystem normalizes that to the root directory itself).
    assert_eq!(
        rooted(Path::new(""), ""),
        "",
        "an empty root with an empty relative path stays empty"
    );
    assert_eq!(
        rooted(Path::new("subdir"), ""),
        "subdir/",
        "joining an empty relative path keeps the root's directory spelling"
    );
}

#[test]
fn edge_path_helpers_and_the_filesystem_agree_on_one_spelling() {
    use redblue::path;

    let _guard = fresh();
    let separator = std::path::MAIN_SEPARATOR;

    // What `path.normalize` answers is the spelling the host spells a cleaned
    // path with: `path.normalize` follows the platform's separator rules.
    let cleaned = path::normalize(&format!(
        "dir{separator}{separator}sub{separator}..{separator}file.txt"
    ));
    assert_eq!(
        cleaned,
        format!("dir{separator}file.txt"),
        "normalize must collapse repeated separators and fold `..`"
    );

    // The playground store follows POSIX: only `/` separates components, so
    // the filesystem half is written with explicit `/` rather than the host's
    // `MAIN_SEPARATOR` (which is `\` on Windows and does not split a key
    // there). Both halves fold `.` and `..` for their own separator.
    memory::write("dir/file.txt", "content").expect("the POSIX path is writable");
    assert_eq!(
        memory::read_to_string("dir/./file.txt")
            .expect("the uncleaned spelling reaches the same file"),
        "content",
        "the filesystem must fold the same segments the path helper folds"
    );

    // A `..` above a root is clamped by both: `path.normalize` cannot climb
    // past `/`, and neither can the filesystem.
    let root = if cfg!(windows) { r"C:\" } else { "/" };
    assert_eq!(
        path::normalize(&format!("{root}..{separator}..{separator}etc")),
        path::normalize(&format!("{root}etc")),
        "`..` above a root must clamp to the root, not climb out of it"
    );

    // `path.join` is where a program builds a filename from parts, and a part
    // that is itself absolute discards the root before it rather than being
    // appended to it: joining is not a way to escape into a chosen directory.
    assert_eq!(
        path::join(&["root".to_string(), "child".to_string()]),
        format!("root{separator}child"),
        "a relative part goes under the root it is joined to"
    );
    let rooted = if cfg!(windows) { r"C:\other" } else { "/other" };
    assert_eq!(
        path::join(&["root".to_string(), rooted.to_string()]),
        rooted,
        "an absolute part replaces the root before it, as the host's own join does"
    );
}
