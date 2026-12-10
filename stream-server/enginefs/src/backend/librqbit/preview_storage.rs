use std::{collections::HashMap, path::Path};

use anyhow::{Context, Result, ensure};
use librqbit::{
    ManagedTorrentShared, TorrentMetadata,
    storage::{BoxStorageFactory, StorageFactory, StorageFactoryExt, TorrentStorage},
};
use parking_lot::Mutex;

const BLOCK_BYTES: usize = 16 * 1024;
const MAX_BLOCKS: usize = 16 * 1024 * 1024 / BLOCK_BYTES;

pub(super) fn factory() -> BoxStorageFactory {
    PreviewStorageFactory.boxed()
}

struct PreviewStorageFactory;

impl StorageFactory for PreviewStorageFactory {
    type Storage = PreviewStorage;

    fn create(&self, _: &ManagedTorrentShared, _: &TorrentMetadata) -> Result<PreviewStorage> {
        Ok(PreviewStorage(Mutex::new(Some(HashMap::new()))))
    }

    fn clone_box(&self) -> BoxStorageFactory {
        factory()
    }
}

type Blocks = HashMap<(usize, u64), Box<[u8; BLOCK_BYTES]>>;

// Offset-keyed blocks avoid reserving an entire file or a season pack for two small reads.
struct PreviewStorage(Mutex<Option<Blocks>>);

impl TorrentStorage for PreviewStorage {
    fn init(&mut self, _: &ManagedTorrentShared, _: &TorrentMetadata) -> Result<()> {
        Ok(())
    }

    fn pread_exact(&self, file: usize, mut offset: u64, mut data: &mut [u8]) -> Result<()> {
        let storage = self.0.lock();
        let blocks = storage.as_ref().context("preview storage stopped")?;
        while !data.is_empty() {
            let within = (offset % BLOCK_BYTES as u64) as usize;
            let count = data.len().min(BLOCK_BYTES - within);
            let block = blocks.get(&(file, offset / BLOCK_BYTES as u64)).context("preview block missing")?;
            data[..count].copy_from_slice(&block[within..within + count]);
            data = &mut data[count..];
            offset += count as u64;
        }
        Ok(())
    }

    fn pwrite_all(&self, file: usize, mut offset: u64, mut data: &[u8]) -> Result<()> {
        let mut storage = self.0.lock();
        let blocks = storage.as_mut().context("preview storage stopped")?;
        while !data.is_empty() {
            let key = (file, offset / BLOCK_BYTES as u64);
            ensure!(blocks.len() < MAX_BLOCKS || blocks.contains_key(&key), "preview storage full");
            let block = blocks.entry(key).or_insert_with(|| Box::new([0; BLOCK_BYTES]));
            let within = (offset % BLOCK_BYTES as u64) as usize;
            let count = data.len().min(BLOCK_BYTES - within);
            block[within..within + count].copy_from_slice(&data[..count]);
            data = &data[count..];
            offset += count as u64;
        }
        Ok(())
    }

    fn remove_file(&self, file: usize, _: &Path) -> Result<()> {
        if let Some(blocks) = self.0.lock().as_mut() {
            blocks.retain(|&(index, _), _| index != file);
        }
        Ok(())
    }

    fn remove_directory_if_empty(&self, _: &Path) -> Result<()> {
        Ok(())
    }

    fn ensure_file_length(&self, _: usize, _: u64) -> Result<()> {
        Ok(())
    }

    fn take(&self) -> Result<Box<dyn TorrentStorage>> {
        Ok(Box::new(Self(Mutex::new(self.0.lock().take()))))
    }
}
