//! What `extract` takes from a runtime archive, in both formats.

use super::*;
use std::io::Write as _;

/// One archive entry: a file, a folder, or a link to elsewhere.
pub(crate) enum Entry {
    File(&'static str, &'static [u8]),
    Dir(&'static str),
    Link(&'static str),
}

fn zip_archive(entries: &[Entry]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for entry in entries {
        match entry {
            Entry::File(path, bytes) => {
                zip.start_file(*path, options).unwrap();
                zip.write_all(bytes).unwrap();
            }
            Entry::Dir(path) => zip.add_directory(*path, options).unwrap(),
            Entry::Link(path) => zip.add_symlink(*path, "elsewhere", options).unwrap(),
        }
    }
    zip.finish().unwrap().into_inner()
}

/// A tar.gz with raw header names, so hostile paths reach the reader unchanged.
fn tar_gz_archive(entries: &[Entry]) -> Vec<u8> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    for entry in entries {
        let (name, kind, data): (&str, _, &[u8]) = match entry {
            Entry::File(path, bytes) => (*path, tar::EntryType::Regular, *bytes),
            Entry::Dir(path) => (*path, tar::EntryType::Directory, b""),
            Entry::Link(path) => (*path, tar::EntryType::Symlink, b""),
        };
        let mut header = tar::Header::new_gnu();
        header.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_entry_type(kind);
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append(&header, data).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}

pub(crate) fn archive(kind: Archive, entries: &[Entry]) -> Vec<u8> {
    match kind {
        Archive::Zip => zip_archive(entries),
        Archive::TarGz => tar_gz_archive(entries),
    }
}

/// Extracts `bytes` as a `kind` archive into a fresh folder; returns the error message,
/// if any, and the names extracted.
fn extract_bytes(kind: Archive, bytes: &[u8]) -> (Option<String>, Vec<String>) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("archive");
    std::fs::write(&path, bytes).unwrap();
    let into = tmp.path().join("into");
    std::fs::create_dir(&into).unwrap();
    let rt = runtime(
        kind,
        Download {
            file: "whisper-test",
            url: "",
            size: 0,
            sha256: "",
        },
    );
    let message = extract(&rt, &path, &into).err().map(|e| match e {
        AgentError::Io(message) => message,
        other => panic!("{other:?}"),
    });
    let mut names: Vec<String> = std::fs::read_dir(&into)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    (message, names)
}

#[test]
fn only_the_pinned_members_are_extracted() {
    for kind in [Archive::Zip, Archive::TarGz] {
        let (message, names) = extract_bytes(kind, &archive(kind, &good_entries()));
        assert_eq!(message, None);
        assert_eq!(names, ["libwhisper.so", "whisper-cli"]);
    }
}

const UNPINNED: &str =
    "its entry \"bin/whisper-cli\" is not the one regular file of 16 bytes pinned there";

/// Archives that must be refused, by case name, with the reason given.
fn bad_entries() -> [(&'static str, Vec<Entry>, String); 6] {
    use Entry::{File, Link};
    const EXE: &[u8] = super::EXE;
    const LIB: &[u8] = super::LIB;
    [
        (
            "parent",
            vec![File("../bin/whisper-cli", EXE)],
            "it holds an entry with an unsafe path \"../bin/whisper-cli\"".into(),
        ),
        (
            "absolute",
            vec![File("/bin/whisper-cli", EXE)],
            "it holds an entry with an unsafe path \"/bin/whisper-cli\"".into(),
        ),
        ("link", vec![Link("bin/whisper-cli")], UNPINNED.into()),
        (
            "size",
            vec![File("bin/whisper-cli", b"fake whisper-cli!")],
            UNPINNED.into(),
        ),
        (
            "hash",
            vec![
                File("bin/whisper-cli", b"fake whisper-CLI"),
                File("bin/libwhisper.so", LIB),
            ],
            format!(
                "bin/whisper-cli has SHA-256 {}, not the pinned {}",
                super::sha(b"fake whisper-CLI"),
                super::sha(EXE)
            ),
        ),
        (
            "missing",
            vec![File("bin/whisper-cli", EXE)],
            "it has no bin/libwhisper.so".into(),
        ),
    ]
}

#[test]
fn a_bad_entry_refuses_the_archive() {
    let cases = bad_entries();
    for kind in [Archive::Zip, Archive::TarGz] {
        for (case, entries, why) in &cases {
            let (message, _) = extract_bytes(kind, &archive(kind, entries));
            assert_eq!(
                message,
                Some(format!("Refusing whisper-test: {why}")),
                "{case} {kind:?}"
            );
        }
    }
}

#[test]
fn a_duplicate_or_a_folder_at_a_member_refuses_the_archive() {
    use Entry::File;
    const EXE: &[u8] = super::EXE;
    const LIB: &[u8] = super::LIB;
    // A duplicate entry: tar keeps both, and zip readers refuse the name clash.
    let twice = [
        File("bin/whisper-cli", EXE),
        File("bin/whisper-cli", EXE),
        File("bin/libwhisper.so", LIB),
    ];
    let (message, _) = extract_bytes(Archive::TarGz, &archive(Archive::TarGz, &twice));
    assert_eq!(message, Some(format!("Refusing whisper-test: {UNPINNED}")));
    let renamed = [
        File("bin/whisper-cli", EXE),
        File("bin/whisper-clj", EXE),
        File("bin/libwhisper.so", LIB),
    ];
    let mut bytes = archive(Archive::Zip, &renamed);
    replace_all(&mut bytes, b"bin/whisper-clj", b"bin/whisper-cli");
    let (message, names) = extract_bytes(Archive::Zip, &bytes);
    assert_eq!(
        message.as_deref(),
        Some("Refusing whisper-test: it names an entry twice")
    );
    assert!(names.is_empty());
    // A folder where a member is pinned.
    let folder = [
        Entry::Dir("bin/whisper-cli"),
        File("bin/libwhisper.so", LIB),
    ];
    let (message, _) = extract_bytes(Archive::TarGz, &archive(Archive::TarGz, &folder));
    assert_eq!(message, Some(format!("Refusing whisper-test: {UNPINNED}")));
}

#[test]
fn a_file_that_is_not_an_archive_is_refused() {
    for kind in [Archive::Zip, Archive::TarGz] {
        let (message, _) = extract_bytes(kind, b"not an archive");
        let message = message.unwrap();
        assert!(
            message.starts_with("Refusing whisper-test: it is damaged ("),
            "{message}"
        );
    }
}

fn replace_all(bytes: &mut [u8], from: &[u8], to: &[u8]) {
    let mut start = 0;
    while let Some(at) = bytes[start..].windows(from.len()).position(|w| w == from) {
        bytes[start + at..start + at + to.len()].copy_from_slice(to);
        start += at + to.len();
    }
}
