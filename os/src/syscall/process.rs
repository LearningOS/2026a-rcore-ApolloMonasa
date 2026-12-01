//! Process management syscalls
use alloc::sync::Arc;

use crate::config::{BIG_STRIDE, PAGE_SIZE, TRAP_CONTEXT_BASE};
use crate::mm::{
    translated_byte_buffer_checked, translated_refmut, translated_str, MapPermission, VirtAddr,
};
use crate::timer::get_time_us;
use crate::{
    loader::get_app_data_by_name,
    task::{
        add_task, current_task, current_user_token, exit_current_and_run_next,
        mmap_current, munmap_current, suspend_current_and_run_next,
    },
};

#[repr(C)]
#[derive(Debug)]
pub struct TimeVal {
    pub sec: usize,
    pub usec: usize,
}

/// task exits and submit an exit code
pub fn sys_exit(exit_code: i32) -> ! {
    trace!("kernel:pid[{}] sys_exit", current_task().unwrap().pid.0);
    exit_current_and_run_next(exit_code);
    panic!("Unreachable in sys_exit!");
}

/// current task gives up resources for other tasks
pub fn sys_yield() -> isize {
    trace!("kernel:pid[{}] sys_yield", current_task().unwrap().pid.0);
    suspend_current_and_run_next();
    0
}

pub fn sys_getpid() -> isize {
    trace!("kernel: sys_getpid pid:{}", current_task().unwrap().pid.0);
    current_task().unwrap().pid.0 as isize
}

pub fn sys_fork() -> isize {
    trace!("kernel:pid[{}] sys_fork", current_task().unwrap().pid.0);
    let current_task = current_task().unwrap();
    let new_task = current_task.fork();
    let new_pid = new_task.pid.0;
    // modify trap context of new_task, because it returns immediately after switching
    let trap_cx = new_task.inner_exclusive_access().get_trap_cx();
    // we do not have to move to next instruction since we have done it before
    // for child process, fork returns 0
    trap_cx.x[10] = 0;
    // add new task to scheduler
    add_task(new_task);
    new_pid as isize
}

pub fn sys_exec(path: *const u8) -> isize {
    trace!("kernel:pid[{}] sys_exec", current_task().unwrap().pid.0);
    let token = current_user_token();
    let path = translated_str(token, path);
    if let Some(data) = get_app_data_by_name(path.as_str()) {
        let task = current_task().unwrap();
        task.exec(data);
        0
    } else {
        -1
    }
}

/// If there is not a child process whose pid is same as given, return -1.
/// Else if there is a child process but it is still running, return -2.
pub fn sys_waitpid(pid: isize, exit_code_ptr: *mut i32) -> isize {
    trace!("kernel::pid[{}] sys_waitpid [{}]", current_task().unwrap().pid.0, pid);
    let task = current_task().unwrap();
    // find a child process

    // ---- access current PCB exclusively
    let mut inner = task.inner_exclusive_access();
    if !inner
        .children
        .iter()
        .any(|p| pid == -1 || pid as usize == p.getpid())
    {
        return -1;
        // ---- release current PCB
    }
    let pair = inner.children.iter().enumerate().find(|(_, p)| {
        // ++++ temporarily access child PCB exclusively
        p.inner_exclusive_access().is_zombie() && (pid == -1 || pid as usize == p.getpid())
        // ++++ release child PCB
    });
    if let Some((idx, _)) = pair {
        let child = inner.children.remove(idx);
        // confirm that child will be deallocated after being removed from children list
        assert_eq!(Arc::strong_count(&child), 1);
        let found_pid = child.getpid();
        // ++++ temporarily access child PCB exclusively
        let exit_code = child.inner_exclusive_access().exit_code;
        // ++++ release child PCB
        *translated_refmut(inner.memory_set.token(), exit_code_ptr) = exit_code;
        found_pid as isize
    } else {
        -2
    }
    // ---- release current PCB automatically
}

/// get time with second and microsecond.
/// 用户指针不能再直接解引用：统一走带映射/权限检查的字节缓冲翻译，
/// TimeVal 跨页时也能被切成两段分别写入
pub fn sys_get_time(ts: *mut TimeVal, _tz: usize) -> isize {
    trace!("kernel:pid[{}] sys_get_time", current_task().unwrap().pid.0);
    let us = get_time_us();
    let tv = TimeVal {
        sec: us / 1_000_000,
        usec: us % 1_000_000,
    };
    let len = core::mem::size_of::<TimeVal>();
    let buffers = translated_byte_buffer_checked(current_user_token(), ts as *const u8, len, true);
    if let Some(buffers) = buffers {
        let src = unsafe {
            core::slice::from_raw_parts(&tv as *const TimeVal as *const u8, len)
        };
        let mut pos = 0;
        for buffer in buffers {
            for byte in buffer.iter_mut() {
                *byte = src[pos];
                pos += 1;
            }
        }
        0
    } else {
        -1
    }
}

/// 在 Linux 中主要用于在内存中映射文件，本次实验简化它的功能，仅用于申请内存。
/// syscall ID：222
/// 申请长度为 len 字节的物理内存（不要求实际物理内存位置，可以随便找一块），
/// 将其映射到 start 开始的虚存，内存页属性为 port
pub fn sys_mmap(start: usize, len: usize, port: usize) -> isize {
    trace!("kernel:pid[{}] sys_mmap", current_task().unwrap().pid.0);
    // 校验：start 页对齐；len 非零；port 必须是 R(1)|W(2) 的非空组合
    if start % PAGE_SIZE != 0 || len == 0 || port == 0 || port & !0x3 != 0 {
        return -1;
    }
    // 区间不得越过 TRAP_CONTEXT_BASE：那里往上是 TrapContext 页和跳板页，
    // 撞上跳板会让 PageTable::map 的 assert 直接打崩内核
    if start >= TRAP_CONTEXT_BASE || TRAP_CONTEXT_BASE - start < len {
        return -1;
    }
    // 用户态 port 位定义（bit0=R, bit1=W）与内核 MapPermission（R=1<<1, W=1<<2）不同，
    // 必须逐位翻译，另加 U 位表示用户态可访问
    let mut perm = MapPermission::U;
    if port & 0x1 != 0 {
        perm |= MapPermission::R;
    }
    if port & 0x2 != 0 {
        perm |= MapPermission::W;
    }
    mmap_current(VirtAddr::from(start), VirtAddr::from(start + len), perm)
}

/// syscall ID：215
/// 取消 [start, start + len) 虚存的映射
pub fn sys_munmap(start: usize, len: usize) -> isize {
    trace!("kernel:pid[{}] sys_munmap", current_task().unwrap().pid.0);
    // munmap 要求 start 与 len 都页对齐
    if start % PAGE_SIZE != 0 || len == 0 || len % PAGE_SIZE != 0 {
        return -1;
    }
    munmap_current(VirtAddr::from(start).into(), VirtAddr::from(start + len).into())
}

/// change data segment size
pub fn sys_sbrk(size: i32) -> isize {
    trace!("kernel:pid[{}] sys_sbrk", current_task().unwrap().pid.0);
    if let Some(old_brk) = current_task().unwrap().change_program_brk(size) {
        old_brk as isize
    } else {
        -1
    }
}

/// syscall ID：400
/// 新建子进程并使其执行 path 对应的程序，成功返回子进程 pid，否则返回 -1。
/// 与 fork + exec 不同：spawn 不复制父进程的地址空间，
/// 而是直接用目标程序的 elf 建立一个全新的地址空间
pub fn sys_spawn(path: *const u8) -> isize {
    let task = current_task().unwrap();
    let path = translated_str(task.get_user_token(), path);
    trace!("kernel:pid[{}] sys_spawn {}", task.pid.0, path.as_str());
    if let Some(data) = get_app_data_by_name(path.as_str()) {
        let new_task = task.spawn(data);
        let new_pid = new_task.pid.0;
        // add new task to scheduler
        add_task(new_task);
        new_pid as isize
    } else {
        -1
    }
}

/// syscall ID：140
/// 设置当前进程优先级为 prio（要求 prio >= 2），
/// 合法时返回 prio，否则返回 -1。
/// 优先级只影响 pass = BIG_STRIDE / prio，已有的 stride 保持不变
pub fn sys_set_priority(prio: isize) -> isize {
    trace!(
        "kernel:pid[{}] sys_set_priority {}",
        current_task().unwrap().pid.0,
        prio
    );
    if prio < 2 {
        return -1;
    }
    let task = current_task().unwrap();
    let mut inner = task.inner_exclusive_access();
    // 优先级极大时商为 0，会让该进程的 stride 永不增长而独占 CPU，至少记 1 步
    inner.pass = (BIG_STRIDE / prio as usize).max(1);
    drop(inner);
    prio
}
