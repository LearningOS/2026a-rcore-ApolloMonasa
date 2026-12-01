//! `Arc<Inode>` -> `OSInodeInner`: In order to open files concurrently
//! we need to wrap `Inode` into `Arc`,but `Mutex` in `Inode` prevents
//! file systems from being accessed simultaneously
//!
//! `UPSafeCell<OSInodeInner>` -> `OSInode`: for static `ROOT_INODE`,we
//! need to wrap `OSInodeInner` into `UPSafeCell`
use super::{File, Stat, StatMode};
use crate::drivers::BLOCK_DEVICE;
use crate::mm::UserBuffer;
use crate::sync::UPSafeCell;
use alloc::sync::Arc;
use alloc::vec::Vec;
use bitflags::*;
use easy_fs::{EasyFileSystem, Inode};
use lazy_static::*;

/// inode in memory
/// A wrapper around a filesystem inode
/// to implement File trait atop
pub struct OSInode {
    readable: bool,
    writable: bool,
    inner: UPSafeCell<OSInodeInner>,
}
/// The OS inode inner in 'UPSafeCell'
pub struct OSInodeInner {
    offset: usize,
    inode: Arc<Inode>,
}

lazy_static! {
    /// 打开中的 inode 表：(inode id, Inode, 打开计数)。
    /// 每次 open_file 产生一个新的 OSInode 时计数加一，OSInode 被 drop（fd 关闭）时减一。
    /// unlink 把 nlink 减到 0 时若仍有进程打开着该文件，就推迟到计数归零时再真正释放，
    /// 这样"先 unlink 后继续读写"不会用到已被回收的 inode/数据块
    static ref OPEN_INODES: UPSafeCell<Vec<(u32, Arc<Inode>, usize)>> =
        unsafe { UPSafeCell::new(Vec::new()) };
}

/// 把 find/create 得到的 Inode 登记进打开表（已在表中则计数加一），返回表中共享的那份 Arc
fn track_inode(inode: Arc<Inode>) -> Arc<Inode> {
    let id = inode.get_inode_id();
    let mut table = OPEN_INODES.exclusive_access();
    if let Some(entry) = table.iter_mut().find(|e| e.0 == id) {
        entry.2 += 1;
        entry.1.clone()
    } else {
        table.push((id, inode.clone(), 1));
        inode
    }
}

/// OSInode 被 drop 时调用：计数减一；减到 0 时移出打开表，
/// 若此时 nlink 已为 0（文件已被 unlink），就真正回收它的数据块与 inode
fn untrack_inode(inode: &Arc<Inode>) {
    let id = inode.get_inode_id();
    let mut table = OPEN_INODES.exclusive_access();
    // 没登记过的 inode（不经 open_file 创建的 OSInode）直接放过
    let idx = match table.iter().position(|e| e.0 == id) {
        Some(idx) => idx,
        None => return,
    };
    table[idx].2 -= 1;
    if table[idx].2 == 0 {
        table.remove(idx);
        drop(table);
        if inode.nlink() == 0 {
            inode.free();
        }
    }
}

/// 该 inode 是否仍有进程打开着（在打开表中）
fn is_inode_open(inode: &Arc<Inode>) -> bool {
    let id = inode.get_inode_id();
    OPEN_INODES.exclusive_access().iter().any(|e| e.0 == id)
}

impl Drop for OSInode {
    fn drop(&mut self) {
        untrack_inode(&self.inner.exclusive_access().inode);
    }
}

impl OSInode {
    /// create a new inode in memory
    pub fn new(readable: bool, writable: bool, inode: Arc<Inode>) -> Self {
        Self {
            readable,
            writable,
            inner: unsafe { UPSafeCell::new(OSInodeInner { offset: 0, inode }) },
        }
    }
    /// read all data from the inode
    pub fn read_all(&self) -> Vec<u8> {
        let mut inner = self.inner.exclusive_access();
        let mut buffer: Vec<u8> = Vec::with_capacity(512);
        buffer.resize(512, 0);
        let mut v: Vec<u8> = Vec::new();
        loop {
            let len = inner.inode.read_at(inner.offset, &mut buffer);
            if len == 0 {
                break;
            }
            inner.offset += len;
            v.extend_from_slice(&buffer[..len]);
        }
        v
    }
    /// collect the stat of the inode: inode 号、类型与硬链接数
    fn stat(&self) -> Stat {
        let inner = self.inner.exclusive_access();
        let is_dir = inner.inode.is_dir();
        Stat {
            dev: 0,
            ino: inner.inode.get_inode_id() as u64,
            mode: if is_dir { StatMode::DIR } else { StatMode::FILE },
            nlink: inner.inode.nlink(),
            pad: [0; 7],
        }
    }
}

lazy_static! {
    /// 根目录 inode，所有路径查找都从这里开始（easy-fs 只支持根目录下的一级文件）
    pub static ref ROOT_INODE: Arc<Inode> = {
        let efs = EasyFileSystem::open(BLOCK_DEVICE.clone());
        Arc::new(EasyFileSystem::root_inode(&efs))
    };
}

/// List all apps in the root directory
pub fn list_apps() {
    println!("/**** APPS ****");
    for app in ROOT_INODE.ls() {
        println!("{}", app);
    }
    println!("**************/");
}

bitflags! {
    ///  The flags argument to the open() system call is constructed by ORing together zero or more of the following values:
    pub struct OpenFlags: u32 {
        /// readyonly
        const RDONLY = 0;
        /// writeonly
        const WRONLY = 1 << 0;
        /// read and write
        const RDWR = 1 << 1;
        /// create new file
        const CREATE = 1 << 9;
        /// truncate file size to 0
        const TRUNC = 1 << 10;
    }
}

impl OpenFlags {
    /// Do not check validity for simplicity
    /// Return (readable, writable)
    pub fn read_write(&self) -> (bool, bool) {
        if self.is_empty() {
            (true, false)
        } else if self.contains(Self::WRONLY) {
            (false, true)
        } else {
            (true, true)
        }
    }
}

/// Open a file
pub fn open_file(name: &str, flags: OpenFlags) -> Option<Arc<OSInode>> {
    let (readable, writable) = flags.read_write();
    if flags.contains(OpenFlags::CREATE) {
        if let Some(inode) = ROOT_INODE.find(name) {
            // clear size
            inode.clear();
            Some(Arc::new(OSInode::new(
                readable,
                writable,
                track_inode(inode),
            )))
        } else {
            // create file
            ROOT_INODE.create(name).map(|inode| {
                Arc::new(OSInode::new(readable, writable, track_inode(inode)))
            })
        }
    } else {
        ROOT_INODE.find(name).map(|inode| {
            if flags.contains(OpenFlags::TRUNC) {
                inode.clear();
            }
            Arc::new(OSInode::new(readable, writable, track_inode(inode)))
        })
    }
}

/// Create a hard link `new_name` pointing to the file `old_name`.
/// Returns false when old_name does not exist, the two names are the same,
/// or new_name is already taken
pub fn link_file(old_name: &str, new_name: &str) -> bool {
    let inode = match ROOT_INODE.find(old_name) {
        Some(inode) => inode,
        None => return false,
    };
    // 目录不允许建立硬链接，否则会破坏目录树的无环结构
    if inode.is_dir() {
        return false;
    }
    ROOT_INODE.link(new_name, &inode)
}

/// Remove the directory entry `name` and decrease its inode's nlink.
/// When nlink reaches 0 and nobody still has the file open, the inode and
/// its data blocks are reclaimed right away; otherwise the reclamation is
/// deferred until the last open fd is closed (see `untrack_inode`).
/// Returns false when the name does not exist
pub fn unlink_file(name: &str) -> bool {
    match ROOT_INODE.unlink(name) {
        Some((inode, nlink)) => {
            if nlink == 0 && !is_inode_open(&inode) {
                inode.free();
            }
            true
        }
        None => false,
    }
}

impl File for OSInode {
    fn readable(&self) -> bool {
        self.readable
    }
    fn writable(&self) -> bool {
        self.writable
    }
    fn fstat(&self) -> Option<Stat> {
        Some(self.stat())
    }
    fn read(&self, mut buf: UserBuffer) -> usize {
        let mut inner = self.inner.exclusive_access();
        let mut total_read_size = 0usize;
        for slice in buf.buffers.iter_mut() {
            let read_size = inner.inode.read_at(inner.offset, *slice);
            if read_size == 0 {
                break;
            }
            inner.offset += read_size;
            total_read_size += read_size;
        }
        total_read_size
    }
    fn write(&self, buf: UserBuffer) -> usize {
        let mut inner = self.inner.exclusive_access();
        let mut total_write_size = 0usize;
        for slice in buf.buffers.iter() {
            let write_size = inner.inode.write_at(inner.offset, *slice);
            assert_eq!(write_size, slice.len());
            inner.offset += write_size;
            total_write_size += write_size;
        }
        total_write_size
    }
}
