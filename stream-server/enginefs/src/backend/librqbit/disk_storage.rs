use std::{path::{Path, PathBuf}, sync::Arc};

use anyhow::Result;
use librqbit::{
    ManagedTorrentShared, TorrentMetadata,
    storage::{
        BoxStorageFactory, StorageFactory, StorageFactoryExt, TorrentStorage,
        filesystem::FilesystemStorageFactory,
    },
};
use parking_lot::Mutex;

use crate::cache_space;

// Share one guard across torrent sessions and hold it for the allocation itself.
static DISK_WRITE: Mutex<()> = Mutex::new(());

pub(super) fn factory(root: PathBuf, hash: String) -> BoxStorageFactory {
    DiskStorageFactory { root, hash }.boxed()
}

#[derive(Clone)]
struct DiskStorageFactory {
    root: PathBuf,
    hash: String,
}

impl StorageFactory for DiskStorageFactory {
    type Storage = DiskStorage;

    fn create(&self, shared: &ManagedTorrentShared, metadata: &TorrentMetadata) -> Result<DiskStorage> {
        let output = self.root.join(&self.hash);
        let files = metadata.file_infos.iter()
            .map(|file| output.join(&file.relative_filename))
            .collect();
        Ok(DiskStorage {
            inner: Box::new(FilesystemStorageFactory::default().create(shared, metadata)?),
            root: self.root.clone(),
            hash: self.hash.clone(),
            files: Arc::new(files),
        })
    }

    fn clone_box(&self) -> BoxStorageFactory {
        self.clone().boxed()
    }
}

struct DiskStorage {
    inner: Box<dyn TorrentStorage>,
    root: PathBuf,
    hash: String,
    files: Arc<Vec<PathBuf>>,
}

impl DiskStorage {
    fn with_space(
        &self,
        file: usize,
        end: u64,
        write_bytes: u64,
        write: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let _guard = DISK_WRITE.lock();
        let len = self.files[file].metadata()?.len();
        // A sparse file can allocate blocks even when written within its current length.
        let growth = end.saturating_sub(len).max(write_bytes);
        if growth > 0
            && let Err(error) = cache_space::require(&self.root, growth)
        {
            if let Some(shortage) = error.downcast_ref::<cache_space::Shortage>() {
                cache_space::record_write_shortage(&self.hash, *shortage);
            }
            return Err(error);
        }
        write()
    }
}

impl TorrentStorage for DiskStorage {
    fn init(&mut self, shared: &ManagedTorrentShared, metadata: &TorrentMetadata) -> Result<()> {
        self.inner.init(shared, metadata)
    }

    fn pread_exact(&self, file: usize, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.inner.pread_exact(file, offset, buf)
    }

    fn pwrite_all(&self, file: usize, offset: u64, buf: &[u8]) -> Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        let bytes = buf.len() as u64;
        self.with_space(file, offset.saturating_add(bytes), bytes, || {
            self.inner.pwrite_all(file, offset, buf)
        })
    }

    fn ensure_file_length(&self, file: usize, length: u64) -> Result<()> {
        self.with_space(file, length, 0, || self.inner.ensure_file_length(file, length))
    }

    fn remove_file(&self, file: usize, filename: &Path) -> Result<()> {
        self.inner.remove_file(file, filename)
    }

    fn remove_directory_if_empty(&self, path: &Path) -> Result<()> {
        self.inner.remove_directory_if_empty(path)
    }

    fn take(&self) -> Result<Box<dyn TorrentStorage>> {
        Ok(Box::new(Self {
            inner: self.inner.take()?,
            root: self.root.clone(),
            hash: self.hash.clone(),
            files: self.files.clone(),
        }))
    }
}
