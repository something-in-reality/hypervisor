//! A new disk's systemd credentials: files written to `/loader/credentials/<name>.cred` on the EFI
//! system partition of its GUID partition table, where systemd keeps credentials on the ESP, so the
//! guest has them at its first boot. They are given to `apply` with the image, written while the
//! disk is made and never after; they are not part of the definition.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;

use gpt::GptConfig;
use gpt::disk::LogicalBlockSize;
use gpt::partition_types;

/// Where systemd keeps credentials on the ESP, from its root.
const DIRECTORY: [&str; 2] = ["loader", "credentials"];

/// The block size the GUID partition table is read with: the one a guest's disk has
/// (Virtualization.framework's block device), so a table laid out for another is not the guest's.
const BLOCK: LogicalBlockSize = LogicalBlockSize::Lb512;

/// A systemd credential for a new disk, as `--credential <name>=<file>` gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credential {
    /// The credential's name, its file's on the ESP without `.cred`: letters, digits, `.`, `_`,
    /// `-` and `@`, not `.` or `..`.
    pub name: String,
    /// The file whose bytes the credential is, read when the disk is made.
    pub file: PathBuf,
}

/// Why a `--credential` was refused.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Invalid {
    /// The argument is not `<name>=<file>` with a file.
    #[error("write `<name>=<file>`")]
    Form,
    #[error(
        "`{0}` is not a credential's name: letters, digits, `.`, `_`, `-` and `@`, not `.` or `..`"
    )]
    Name(String),
    /// The file is `-`: standard input is the image's.
    #[error("a credential's file is not `-`: standard input is the image's")]
    StandardInput,
}

/// Why a new disk's credentials were not written.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("credential `{name}`: `{file}` was not read")]
    Read {
        name: String,
        file: PathBuf,
        #[source]
        source: io::Error,
    },
    /// The image's GUID partition table is missing or does not read.
    #[error("the image has no GUID partition table for its credentials")]
    Table(#[source] gpt::GptError),
    #[error("the image has no EFI system partition for its credentials")]
    NoEsp,
    #[error("the image's EFI system partition is not a FAT file system")]
    NotFat(#[source] io::Error),
    #[error("credential `{name}` was not written to the image's EFI system partition")]
    Write {
        name: String,
        #[source]
        source: io::Error,
    },
    /// The file system's own records (its free clusters, its clean flag) were not written back.
    #[error("the image's EFI system partition was not closed")]
    Close(#[source] io::Error),
}

/// Whether `name` is a credential's name: letters, digits, `.`, `_`, `-` and `@`, not empty and
/// not `.` or `..`. Each is a name systemd takes for a credential and a file's name on FAT.
pub fn named(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-@".contains(&byte))
}

/// `<name>=<file>`, as `--credential` takes it.
pub fn parse(text: &str) -> Result<Credential, Invalid> {
    let (name, file) = text.split_once('=').ok_or(Invalid::Form)?;
    if !named(name) {
        return Err(Invalid::Name(name.to_owned()));
    }
    match file {
        "" => Err(Invalid::Form),
        "-" => Err(Invalid::StandardInput),
        file => Ok(Credential {
            name: name.to_owned(),
            file: file.into(),
        }),
    }
}

impl Credential {
    /// The credential's name and bytes, read from its file.
    pub fn read(&self) -> Result<(String, Vec<u8>), Error> {
        std::fs::read(&self.file)
            .map(|bytes| (self.name.clone(), bytes))
            .map_err(|source| Error::Read {
                name: self.name.clone(),
                file: self.file.clone(),
                source,
            })
    }
}

/// Writes each credential, a name and its bytes, to `/loader/credentials/<name>.cred` on the EFI
/// system partition of `disk`, a GPT disk: the first partition of that type, a FAT file system.
/// The directories are made where absent and a credential's file is replaced; nothing else on
/// the partition changes. Nothing is read or written when there are no credentials.
pub fn write(disk: &File, credentials: &[(String, Vec<u8>)]) -> Result<(), Error> {
    if credentials.is_empty() {
        return Ok(());
    }
    let (start, length) = esp(disk)?;
    let volume = fatfs::FileSystem::new(Slice::new(disk, start, length), fatfs::FsOptions::new())
        .map_err(Error::NotFat)?;
    for (name, bytes) in credentials {
        let written = (|| {
            let root = volume.root_dir();
            let directory = DIRECTORY
                .iter()
                .try_fold(root, |directory, name| directory.create_dir(name))?;
            let mut file = directory.create_file(&format!("{name}.cred"))?;
            file.truncate()?;
            file.write_all(bytes)?;
            file.flush()
        })();
        written.map_err(|source| Error::Write {
            name: name.clone(),
            source,
        })?;
    }
    volume.unmount().map_err(Error::Close)
}

/// The byte range of the EFI system partition of the GPT disk `disk`: its start and length.
fn esp(disk: &File) -> Result<(u64, u64), Error> {
    let table = GptConfig::new()
        .writable(false)
        .logical_block_size(BLOCK)
        .open_from_device(disk)
        .map_err(Error::Table)?;
    let esp = table
        .partitions()
        .values()
        .find(|partition| partition.part_type_guid == partition_types::EFI)
        .ok_or(Error::NoEsp)?;
    let range = esp
        .bytes_start(BLOCK)
        .and_then(|start| esp.bytes_len(BLOCK).map(|length| (start, length)));
    range.map_err(|error| Error::Table(error.into()))
}

/// A partition of a disk file as a volume of its own: bytes `start..start + length` of the file,
/// at positions from 0.
struct Slice<'a> {
    disk: &'a File,
    start: u64,
    length: u64,
    position: u64,
}

impl<'a> Slice<'a> {
    fn new(disk: &'a File, start: u64, length: u64) -> Self {
        Slice {
            disk,
            start,
            length,
            position: 0,
        }
    }

    /// How many of `wanted` bytes lie before the partition's end, from the position.
    fn within(&self, wanted: usize) -> usize {
        let left = self.length.saturating_sub(self.position);
        usize::try_from(left).map_or(wanted, |left| wanted.min(left))
    }
}

impl Read for Slice<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.within(buffer.len());
        let read = self
            .disk
            .read_at(&mut buffer[..count], self.start + self.position)?;
        self.position += read as u64;
        Ok(read)
    }
}

impl Write for Slice<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let count = self.within(buffer.len());
        let written = self
            .disk
            .write_at(&buffer[..count], self.start + self.position)?;
        self.position += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Slice<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let position = match to {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(offset) => self.length.checked_add_signed(offset),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
        };
        match position.filter(|&position| position <= self.length) {
            Some(position) => {
                self.position = position;
                Ok(position)
            }
            None => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a seek outside the partition",
            )),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;

    use std::path::Path;

    use proptest::prelude::*;

    use super::*;

    /// The test disk's size and its partition's: 4 MiB, a 2 MiB partition at 1 MiB.
    pub const SIZE: u64 = 4 << 20;
    const PARTITION: u64 = 2 << 20;

    /// What a test disk's partition holds.
    #[derive(Clone, Copy)]
    pub enum Holds {
        /// An EFI system partition with a FAT file system.
        Esp,
        /// An EFI system partition of zeros.
        Unformatted,
        /// A Linux file system's partition, no ESP.
        Linux,
    }

    /// Makes a GPT disk image at `path` with one partition, which `holds` says, and returns the
    /// partition's start.
    pub fn disk(path: &Path, holds: Holds) -> u64 {
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .unwrap();
        file.set_len(SIZE).unwrap();
        let mut table = GptConfig::new()
            .writable(true)
            .logical_block_size(BLOCK)
            .create_from_device(&file, None)
            .unwrap();
        table.update_partitions(BTreeMap::new()).unwrap();
        let kind = match holds {
            Holds::Esp | Holds::Unformatted => partition_types::EFI,
            Holds::Linux => partition_types::LINUX_FS,
        };
        let id = table
            .add_partition("part", PARTITION, kind, 0, Some(2048))
            .unwrap();
        let start = table.partitions()[&id].bytes_start(BLOCK).unwrap();
        table.write().unwrap();
        if let Holds::Esp = holds {
            fatfs::format_volume(
                Slice::new(&file, start, PARTITION),
                fatfs::FormatVolumeOptions::new(),
            )
            .unwrap();
        }
        start
    }

    /// The ESP of `disk`, mounted.
    fn mounted(disk: &File) -> fatfs::FileSystem<Slice<'_>> {
        let (start, length) = esp(disk).unwrap();
        fatfs::FileSystem::new(Slice::new(disk, start, length), fatfs::FsOptions::new()).unwrap()
    }

    /// The bytes of the file at `path` on the ESP of `disk`.
    pub fn on_esp(disk: &File, path: &str) -> Vec<u8> {
        let volume = mounted(disk);
        let mut bytes = Vec::new();
        volume
            .root_dir()
            .open_file(path)
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        bytes
    }

    fn put(disk: &File, path: &str, bytes: &[u8]) {
        let volume = mounted(disk);
        let (directories, name) = path.rsplit_once('/').unwrap();
        let directory = directories
            .split('/')
            .fold(volume.root_dir(), |directory, name| {
                directory.create_dir(name).unwrap()
            });
        let mut file = directory.create_file(name).unwrap();
        file.write_all(bytes).unwrap();
        file.flush().unwrap();
        drop((file, directory));
        volume.unmount().unwrap();
    }

    fn open(path: &Path) -> File {
        File::options().read(true).write(true).open(path).unwrap()
    }

    #[test]
    fn a_credential_lands_on_the_esp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disk.raw");
        disk(&path, Holds::Esp);
        let file = open(&path);
        // A fresh ESP: `loader/` and `credentials/` are made.
        write(&file, &[("locket".into(), b"first".to_vec())]).unwrap();
        assert_eq!(on_esp(&file, "loader/credentials/locket.cred"), b"first");

        // A longer credential replaced by a shorter one; the rest of the ESP is kept.
        put(&file, "EFI/BOOT/BOOTAA64.EFI", b"boot");
        put(&file, "loader/entries/nixos.conf", b"entry");
        put(&file, "loader/credentials/other.cred", b"other");
        write(
            &file,
            &[("locket".into(), b"a much longer credential".to_vec())],
        )
        .unwrap();
        write(
            &file,
            &[
                ("locket".into(), b"short".to_vec()),
                ("vm.id@host_1-a".into(), b"\0binary\xff".to_vec()),
            ],
        )
        .unwrap();
        assert_eq!(on_esp(&file, "loader/credentials/locket.cred"), b"short");
        assert_eq!(
            on_esp(&file, "loader/credentials/vm.id@host_1-a.cred"),
            b"\0binary\xff"
        );
        assert_eq!(on_esp(&file, "loader/credentials/other.cred"), b"other");
        assert_eq!(on_esp(&file, "loader/entries/nixos.conf"), b"entry");
        assert_eq!(on_esp(&file, "EFI/BOOT/BOOTAA64.EFI"), b"boot");
        // The volume was closed: its clean flag is set again.
        let volume = mounted(&file);
        assert!(!volume.read_status_flags().unwrap().dirty());
    }

    #[test]
    fn a_disk_without_an_esp_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let credential = [("locket".to_owned(), b"x".to_vec())];
        let path = dir.path().join("linux.raw");
        disk(&path, Holds::Linux);
        assert!(matches!(
            write(&open(&path), &credential),
            Err(Error::NoEsp)
        ));
        let path = dir.path().join("unformatted.raw");
        disk(&path, Holds::Unformatted);
        assert!(matches!(
            write(&open(&path), &credential),
            Err(Error::NotFat(_))
        ));
        let path = dir.path().join("zeros.raw");
        std::fs::write(&path, vec![0; SIZE as usize]).unwrap();
        assert!(matches!(
            write(&open(&path), &credential),
            Err(Error::Table(_))
        ));
        // Without credentials a disk is not read.
        write(&open(&path), &[]).unwrap();
    }

    #[test]
    fn a_credential_is_parsed() {
        assert_eq!(
            parse("locket=/run/secrets/vm.cred"),
            Ok(Credential {
                name: "locket".into(),
                file: "/run/secrets/vm.cred".into(),
            })
        );
        assert_eq!(parse("a.b_c-d@e=f=g").unwrap().file, Path::new("f=g"));
        assert_eq!(parse("locket"), Err(Invalid::Form));
        assert_eq!(parse("locket="), Err(Invalid::Form));
        assert_eq!(parse("locket=-"), Err(Invalid::StandardInput));
        for name in ["", ".", "..", "a/b", "a b", "a:b", "é", "a\0"] {
            assert_eq!(
                parse(&format!("{name}=/f")),
                Err(Invalid::Name(name.into())),
                "{name:?}"
            );
        }
    }

    proptest! {
        /// A name of systemd's letters is a credential's name, unless it is `.` or `..`.
        #[test]
        fn a_name_of_its_letters_is_valid(name in "[A-Za-z0-9._@-]{1,40}") {
            prop_assert_eq!(named(&name), name != "." && name != "..");
        }

        /// A name with any other character is refused.
        #[test]
        fn a_name_with_another_character_is_refused(
            before in "[a-z]{0,4}",
            other in "[^A-Za-z0-9._@-]",
            after in "[a-z]{0,4}",
        ) {
            prop_assert!(!named(&[before, other, after].concat()));
        }
    }
}
