use super::{
    block_cache_sync_all, get_block_cache, BlockDevice, DirEntry, DiskInode, DiskInodeType,
    EasyFileSystem, DIRENT_SZ, NAME_LENGTH_LIMIT,
};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use spin::{Mutex, MutexGuard};
/// Virtual filesystem layer over easy-fs
pub struct Inode {
    block_id: usize,
    block_offset: usize,
    fs: Arc<Mutex<EasyFileSystem>>,
    block_device: Arc<dyn BlockDevice>,
}

impl Inode {
    /// Create a vfs inode
    pub fn new(
        block_id: u32,
        block_offset: usize,
        fs: Arc<Mutex<EasyFileSystem>>,
        block_device: Arc<dyn BlockDevice>,
    ) -> Self {
        Self {
            block_id: block_id as usize,
            block_offset,
            fs,
            block_device,
        }
    }
    /// Call a function over a disk inode to read it
    fn read_disk_inode<V>(&self, f: impl FnOnce(&DiskInode) -> V) -> V {
        get_block_cache(self.block_id, Arc::clone(&self.block_device))
            .lock()
            .read(self.block_offset, f)
    }
    /// Call a function over a disk inode to modify it
    fn modify_disk_inode<V>(&self, f: impl FnOnce(&mut DiskInode) -> V) -> V {
        get_block_cache(self.block_id, Arc::clone(&self.block_device))
            .lock()
            .modify(self.block_offset, f)
    }
    /// Find inode under a disk inode by name
    fn find_inode_id(&self, name: &str, disk_inode: &DiskInode) -> Option<u32> {
        // assert it is a directory
        assert!(disk_inode.is_dir());
        let file_count = (disk_inode.size as usize) / DIRENT_SZ;
        let mut dirent = DirEntry::empty();
        for i in 0..file_count {
            assert_eq!(
                disk_inode.read_at(DIRENT_SZ * i, dirent.as_bytes_mut(), &self.block_device,),
                DIRENT_SZ,
            );
            if dirent.name() == name {
                return Some(dirent.inode_id() as u32);
            }
        }
        None
    }
    /// Find inode under current inode by name
    pub fn find(&self, name: &str) -> Option<Arc<Inode>> {
        let fs = self.fs.lock();
        self.read_disk_inode(|disk_inode| {
            self.find_inode_id(name, disk_inode).map(|inode_id| {
                let (block_id, block_offset) = fs.get_disk_inode_pos(inode_id);
                Arc::new(Self::new(
                    block_id,
                    block_offset,
                    self.fs.clone(),
                    self.block_device.clone(),
                ))
            })
        })
    }
    /// Increase the size of a disk inode
    fn increase_size(
        &self,
        new_size: u32,
        disk_inode: &mut DiskInode,
        fs: &mut MutexGuard<EasyFileSystem>,
    ) {
        if new_size < disk_inode.size {
            return;
        }
        let blocks_needed = disk_inode.blocks_num_needed(new_size);
        let mut v: Vec<u32> = Vec::new();
        for _ in 0..blocks_needed {
            v.push(fs.alloc_data());
        }
        disk_inode.increase_size(new_size, v, &self.block_device);
    }
    /// Create inode under current inode by name
    pub fn create(&self, name: &str) -> Option<Arc<Inode>> {
        let mut fs = self.fs.lock();
        let op = |root_inode: &DiskInode| {
            // assert it is a directory
            assert!(root_inode.is_dir());
            // has the file been created?
            self.find_inode_id(name, root_inode)
        };
        if self.read_disk_inode(op).is_some() {
            return None;
        }
        // create a new file
        // 先找被 unlink 清空的目录项槽位复用，找不到才在目录末尾追加
        let empty_slot = self.read_disk_inode(|root_inode| self.find_empty_slot(root_inode));
        // alloc a inode with an indirect block
        let new_inode_id = fs.alloc_inode();
        // initialize inode
        let (new_inode_block_id, new_inode_block_offset) = fs.get_disk_inode_pos(new_inode_id);
        get_block_cache(new_inode_block_id as usize, Arc::clone(&self.block_device))
            .lock()
            .modify(new_inode_block_offset, |new_inode: &mut DiskInode| {
                new_inode.initialize(DiskInodeType::File);
            });
        self.modify_disk_inode(|root_inode| {
            let dirent = DirEntry::new(name, new_inode_id);
            if let Some(slot) = empty_slot {
                root_inode.write_at(slot * DIRENT_SZ, dirent.as_bytes(), &self.block_device);
            } else {
                // append file in the dirent
                let file_count = (root_inode.size as usize) / DIRENT_SZ;
                let new_size = (file_count + 1) * DIRENT_SZ;
                // increase size
                self.increase_size(new_size as u32, root_inode, &mut fs);
                // write dirent
                root_inode.write_at(file_count * DIRENT_SZ, dirent.as_bytes(), &self.block_device);
            }
        });

        let (block_id, block_offset) = fs.get_disk_inode_pos(new_inode_id);
        block_cache_sync_all();
        // return inode
        Some(Arc::new(Self::new(
            block_id,
            block_offset,
            self.fs.clone(),
            self.block_device.clone(),
        )))
        // release efs lock automatically by compiler
    }
    /// 在目录里找一个空目录项槽位（unlink 留下的墓碑），没有则返回 None
    fn find_empty_slot(&self, disk_inode: &DiskInode) -> Option<usize> {
        assert!(disk_inode.is_dir());
        let file_count = (disk_inode.size as usize) / DIRENT_SZ;
        let mut dirent = DirEntry::empty();
        for i in 0..file_count {
            assert_eq!(
                disk_inode.read_at(DIRENT_SZ * i, dirent.as_bytes_mut(), &self.block_device,),
                DIRENT_SZ,
            );
            if dirent.is_empty() {
                return Some(i);
            }
        }
        None
    }
    /// 在当前目录下为 inode 建立一个名为 name 的目录项（硬链接），并令其 nlink 加一。
    /// 名字为空、超长或已存在时返回 false
    pub fn link(&self, name: &str, inode: &Inode) -> bool {
        if name.is_empty() || name.len() > NAME_LENGTH_LIMIT {
            return false;
        }
        let mut fs = self.fs.lock();
        if self
            .read_disk_inode(|dir| self.find_inode_id(name, dir))
            .is_some()
        {
            return false;
        }
        let empty_slot = self.read_disk_inode(|dir| self.find_empty_slot(dir));
        let inode_id = inode.inode_id_with(&fs);
        self.modify_disk_inode(|dir| {
            let dirent = DirEntry::new(name, inode_id);
            if let Some(slot) = empty_slot {
                dir.write_at(slot * DIRENT_SZ, dirent.as_bytes(), &self.block_device);
            } else {
                let file_count = (dir.size as usize) / DIRENT_SZ;
                let new_size = (file_count + 1) * DIRENT_SZ;
                self.increase_size(new_size as u32, dir, &mut fs);
                dir.write_at(file_count * DIRENT_SZ, dirent.as_bytes(), &self.block_device);
            }
        });
        inode.modify_disk_inode(|disk_inode| {
            disk_inode.increase_nlink();
        });
        block_cache_sync_all();
        true
    }
    /// 删除当前目录下名为 name 的目录项，并令对应 inode 的 nlink 减一。
    /// 成功时返回 (该文件的 inode, 剩余链接数)；名字为空、超长或不存在时返回 None。
    /// 注意链接数减到 0 时并不在这里释放 inode，由调用方决定何时回收
    pub fn unlink(&self, name: &str) -> Option<(Arc<Inode>, u32)> {
        if name.is_empty() || name.len() > NAME_LENGTH_LIMIT {
            return None;
        }
        let fs = self.fs.lock();
        let inode_id = self.modify_disk_inode(|dir| {
            assert!(dir.is_dir());
            let file_count = (dir.size as usize) / DIRENT_SZ;
            let mut dirent = DirEntry::empty();
            for i in 0..file_count {
                assert_eq!(
                    dir.read_at(DIRENT_SZ * i, dirent.as_bytes_mut(), &self.block_device),
                    DIRENT_SZ,
                );
                if dirent.name() == name {
                    // 把整个目录项清零作为墓碑（name[0] == 0），之后 create/link 可复用该槽位
                    dir.write_at(DIRENT_SZ * i, &[0u8; DIRENT_SZ], &self.block_device);
                    return Some(dirent.inode_id());
                }
            }
            None
        })?;
        let (block_id, block_offset) = fs.get_disk_inode_pos(inode_id);
        let inode = Arc::new(Self::new(
            block_id,
            block_offset,
            self.fs.clone(),
            self.block_device.clone(),
        ));
        let nlink = inode.modify_disk_inode(|disk_inode| disk_inode.decrease_nlink());
        block_cache_sync_all();
        Some((inode, nlink))
    }
    /// Get inode id of current inode. Calling it needs the efs lock held by caller
    fn inode_id_with(&self, fs: &EasyFileSystem) -> u32 {
        fs.get_inode_id(self.block_id as u32, self.block_offset)
    }
    /// Get inode id of current inode
    pub fn get_inode_id(&self) -> u32 {
        let fs = self.fs.lock();
        self.inode_id_with(&fs)
    }
    /// Get the number of hard links of current inode
    pub fn nlink(&self) -> u32 {
        let _fs = self.fs.lock();
        self.read_disk_inode(|disk_inode| disk_inode.nlink)
    }
    /// Whether current inode is a directory
    pub fn is_dir(&self) -> bool {
        let _fs = self.fs.lock();
        self.read_disk_inode(|disk_inode| disk_inode.is_dir())
    }
    /// 真正删除一个硬链接数已为 0 的普通文件：回收它的全部数据块以及 inode 本身
    pub fn free(&self) {
        let mut fs = self.fs.lock();
        self.modify_disk_inode(|disk_inode| {
            assert!(disk_inode.is_file() && disk_inode.nlink == 0);
            let size = disk_inode.size;
            let data_blocks_dealloc = disk_inode.clear_size(&self.block_device);
            assert!(data_blocks_dealloc.len() == DiskInode::total_blocks(size) as usize);
            for data_block in data_blocks_dealloc.into_iter() {
                fs.dealloc_data(data_block);
            }
        });
        let inode_id = self.inode_id_with(&fs);
        fs.dealloc_inode(inode_id);
        block_cache_sync_all();
    }
    /// List inodes under current inode
    pub fn ls(&self) -> Vec<String> {
        let _fs = self.fs.lock();
        self.read_disk_inode(|disk_inode| {
            let file_count = (disk_inode.size as usize) / DIRENT_SZ;
            let mut v: Vec<String> = Vec::new();
            for i in 0..file_count {
                let mut dirent = DirEntry::empty();
                assert_eq!(
                    disk_inode.read_at(i * DIRENT_SZ, dirent.as_bytes_mut(), &self.block_device,),
                    DIRENT_SZ,
                );
                // 跳过被 unlink 清空的墓碑槽位
                if !dirent.is_empty() {
                    v.push(String::from(dirent.name()));
                }
            }
            v
        })
    }
    /// Read data from current inode
    pub fn read_at(&self, offset: usize, buf: &mut [u8]) -> usize {
        let _fs = self.fs.lock();
        self.read_disk_inode(|disk_inode| disk_inode.read_at(offset, buf, &self.block_device))
    }
    /// Write data to current inode
    pub fn write_at(&self, offset: usize, buf: &[u8]) -> usize {
        let mut fs = self.fs.lock();
        let size = self.modify_disk_inode(|disk_inode| {
            self.increase_size((offset + buf.len()) as u32, disk_inode, &mut fs);
            disk_inode.write_at(offset, buf, &self.block_device)
        });
        block_cache_sync_all();
        size
    }
    /// Clear the data in current inode
    pub fn clear(&self) {
        let mut fs = self.fs.lock();
        self.modify_disk_inode(|disk_inode| {
            let size = disk_inode.size;
            let data_blocks_dealloc = disk_inode.clear_size(&self.block_device);
            assert!(data_blocks_dealloc.len() == DiskInode::total_blocks(size) as usize);
            for data_block in data_blocks_dealloc.into_iter() {
                fs.dealloc_data(data_block);
            }
        });
        block_cache_sync_all();
    }
}
