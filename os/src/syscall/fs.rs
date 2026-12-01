//! File and filesystem-related syscalls
use crate::fs::{link_file, open_file, unlink_file, OpenFlags, Stat};
use crate::mm::{translated_byte_buffer, translated_str, UserBuffer};
use crate::task::{current_task, current_user_token};

pub fn sys_write(fd: usize, buf: *const u8, len: usize) -> isize {
    trace!("kernel:pid[{}] sys_write", current_task().unwrap().pid.0);
    let token = current_user_token();
    let task = current_task().unwrap();
    let inner = task.inner_exclusive_access();
    if fd >= inner.fd_table.len() {
        return -1;
    }
    if let Some(file) = &inner.fd_table[fd] {
        if !file.writable() {
            return -1;
        }
        let file = file.clone();
        // release current task TCB manually to avoid multi-borrow
        drop(inner);
        file.write(UserBuffer::new(translated_byte_buffer(token, buf, len))) as isize
    } else {
        -1
    }
}

pub fn sys_read(fd: usize, buf: *const u8, len: usize) -> isize {
    trace!("kernel:pid[{}] sys_read", current_task().unwrap().pid.0);
    let token = current_user_token();
    let task = current_task().unwrap();
    let inner = task.inner_exclusive_access();
    if fd >= inner.fd_table.len() {
        return -1;
    }
    if let Some(file) = &inner.fd_table[fd] {
        let file = file.clone();
        if !file.readable() {
            return -1;
        }
        // release current task TCB manually to avoid multi-borrow
        drop(inner);
        trace!("kernel: sys_read .. file.read");
        file.read(UserBuffer::new(translated_byte_buffer(token, buf, len))) as isize
    } else {
        -1
    }
}

pub fn sys_open(path: *const u8, flags: u32) -> isize {
    trace!("kernel:pid[{}] sys_open", current_task().unwrap().pid.0);
    let task = current_task().unwrap();
    let token = current_user_token();
    let path = translated_str(token, path);
    if let Some(inode) = open_file(path.as_str(), OpenFlags::from_bits(flags).unwrap()) {
        let mut inner = task.inner_exclusive_access();
        let fd = inner.alloc_fd();
        inner.fd_table[fd] = Some(inode);
        fd as isize
    } else {
        -1
    }
}

pub fn sys_close(fd: usize) -> isize {
    trace!("kernel:pid[{}] sys_close", current_task().unwrap().pid.0);
    let task = current_task().unwrap();
    let mut inner = task.inner_exclusive_access();
    if fd >= inner.fd_table.len() {
        return -1;
    }
    if inner.fd_table[fd].is_none() {
        return -1;
    }
    inner.fd_table[fd].take();
    0
}

/// syscall ID：80
/// 获取 fd 所指文件的状态（inode 号、类型、硬链接数）并写入用户态的 Stat 结构。
/// fd 非法或该文件没有磁盘 inode（stdin/stdout）时返回 -1
pub fn sys_fstat(fd: usize, st: *mut Stat) -> isize {
    trace!(
        "kernel:pid[{}] sys_fstat fd {}",
        current_task().unwrap().pid.0,
        fd
    );
    let task = current_task().unwrap();
    let token = current_user_token();
    let inner = task.inner_exclusive_access();
    if fd >= inner.fd_table.len() {
        return -1;
    }
    // 文件实现了 File::fstat 才有 Stat 可取
    let stat = match &inner.fd_table[fd] {
        Some(file) => match file.fstat() {
            Some(stat) => stat,
            None => return -1,
        },
        None => return -1,
    };
    drop(inner);
    let len = core::mem::size_of::<Stat>();
    let src = unsafe { core::slice::from_raw_parts(&stat as *const Stat as *const u8, len) };
    let mut user_buf = UserBuffer::new(translated_byte_buffer(token, st as *const u8, len));
    let mut idx = 0;
    for slice in user_buf.buffers.iter_mut() {
        for byte in slice.iter_mut() {
            *byte = src[idx];
            idx += 1;
        }
    }
    0
}

/// syscall ID：37
/// 为 old_name 指向的文件建立名为 new_name 的硬链接（两个目录项指向同一个 inode）。
/// 成功返回 0；文件不存在、新旧同名、新名已被占用或目标是目录时返回 -1
pub fn sys_linkat(old_name: *const u8, new_name: *const u8) -> isize {
    let token = current_user_token();
    let old_name = translated_str(token, old_name);
    let new_name = translated_str(token, new_name);
    trace!(
        "kernel:pid[{}] sys_linkat {} -> {}",
        current_task().unwrap().pid.0,
        old_name.as_str(),
        new_name.as_str()
    );
    if old_name.is_empty() || new_name.is_empty() {
        return -1;
    }
    if link_file(old_name.as_str(), new_name.as_str()) {
        0
    } else {
        -1
    }
}

/// syscall ID：35
/// 删除名为 name 的目录项并把其 inode 的硬链接数减一；
/// 链接数归零时回收该文件的数据块与 inode（若仍有进程打开着则推迟到最后一个 fd 关闭）。
/// 成功返回 0，文件不存在时返回 -1
pub fn sys_unlinkat(name: *const u8) -> isize {
    let token = current_user_token();
    let name = translated_str(token, name);
    trace!(
        "kernel:pid[{}] sys_unlinkat {}",
        current_task().unwrap().pid.0,
        name.as_str()
    );
    if name.is_empty() {
        return -1;
    }
    if unlink_file(name.as_str()) {
        0
    } else {
        -1
    }
}
