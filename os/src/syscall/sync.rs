use crate::sync::{Condvar, Mutex, MutexBlocking, MutexSpin, Semaphore};
use crate::task::{block_current_and_run_next, current_process, current_task, Acquire};
use crate::timer::{add_timer, get_time_ms};
use alloc::sync::Arc;

/// 死锁检测判定为死锁时，mutex_lock / semaphore_down 的返回值
pub const DEADLOCK: isize = -0xdead;

/// 当前线程的 tid
fn current_tid() -> usize {
    current_task()
        .unwrap()
        .inner_exclusive_access()
        .res
        .as_ref()
        .unwrap()
        .tid
}

/// 是否为当前进程开启了死锁检测
fn deadlock_detect_enabled() -> bool {
    current_process()
        .inner_exclusive_access()
        .deadlock_detect_enabled
}

/// 加锁的完整流程：先过银行家算法，再调用真正的互斥锁。
/// 判定为死锁时直接返回 DEADLOCK，不去阻塞；自旋锁要在真正拿到锁之后才记账
fn lock_mutex(mutex: Arc<dyn Mutex>, mutex_id: usize) -> isize {
    if !deadlock_detect_enabled() {
        mutex.lock();
        return 0;
    }
    let tid = current_tid();
    let process = current_process();
    let mut process_inner = process.inner_exclusive_access();
    let handover = process_inner.mutex_detector.is_handover(mutex_id);
    let verdict = process_inner.mutex_detector.acquire(tid, mutex_id);
    drop(process_inner);
    match verdict {
        Acquire::Deadlock => DEADLOCK,
        _ => {
            // Granted：锁空闲，立即返回；Wait：系统仍安全，可以放心阻塞等唤醒
            mutex.lock();
            if !handover {
                current_process()
                    .inner_exclusive_access()
                    .mutex_detector
                    .confirm(tid, mutex_id);
            }
            0
        }
    }
}

/// P 操作的完整流程：先过银行家算法，再调用真正的信号量 down
fn down_semaphore(sem: Arc<Semaphore>, sem_id: usize) -> isize {
    if !deadlock_detect_enabled() {
        sem.down();
        return 0;
    }
    let tid = current_tid();
    let verdict = current_process()
        .inner_exclusive_access()
        .semaphore_detector
        .acquire(tid, sem_id);
    match verdict {
        Acquire::Deadlock => DEADLOCK,
        _ => {
            sem.down();
            0
        }
    }
}

/// 归还在矩阵里的一个单位（mutex 与 semaphore 共用）
fn release_in_detector(is_mutex: bool, tid: usize, res: usize) {
    let process = current_process();
    let mut process_inner = process.inner_exclusive_access();
    if !process_inner.deadlock_detect_enabled {
        return;
    }
    if is_mutex {
        process_inner.mutex_detector.release(tid, res);
    } else {
        process_inner.semaphore_detector.release(tid, res);
    }
}
/// sleep syscall
pub fn sys_sleep(ms: usize) -> isize {
    trace!(
        "kernel:pid[{}] tid[{}] sys_sleep",
        current_task().unwrap().process.upgrade().unwrap().getpid(),
        current_task()
            .unwrap()
            .inner_exclusive_access()
            .res
            .as_ref()
            .unwrap()
            .tid
    );
    let expire_ms = get_time_ms() + ms;
    let task = current_task().unwrap();
    add_timer(expire_ms, task);
    block_current_and_run_next();
    0
}
/// mutex create syscall
pub fn sys_mutex_create(blocking: bool) -> isize {
    trace!(
        "kernel:pid[{}] tid[{}] sys_mutex_create",
        current_task().unwrap().process.upgrade().unwrap().getpid(),
        current_task()
            .unwrap()
            .inner_exclusive_access()
            .res
            .as_ref()
            .unwrap()
            .tid
    );
    let process = current_process();
    let mutex: Option<Arc<dyn Mutex>> = if !blocking {
        Some(Arc::new(MutexSpin::new()))
    } else {
        Some(Arc::new(MutexBlocking::new()))
    };
    let mut process_inner = process.inner_exclusive_access();
    let id = if let Some(id) = process_inner
        .mutex_list
        .iter()
        .enumerate()
        .find(|(_, item)| item.is_none())
        .map(|(id, _)| id)
    {
        process_inner.mutex_list[id] = mutex;
        id
    } else {
        process_inner.mutex_list.push(mutex);
        process_inner.mutex_list.len() - 1
    };
    // 死锁检测：每把互斥锁是一类只有 1 个单位的资源；
    // 阻塞锁在 unlock 时把锁直接移交给队首等待者，自旋锁则由竞争者自行抢取
    if process_inner.deadlock_detect_enabled {
        process_inner.mutex_detector.add_resource(1, blocking);
    }
    id as isize
}
/// mutex lock syscall
pub fn sys_mutex_lock(mutex_id: usize) -> isize {
    trace!(
        "kernel:pid[{}] tid[{}] sys_mutex_lock",
        current_task().unwrap().process.upgrade().unwrap().getpid(),
        current_task()
            .unwrap()
            .inner_exclusive_access()
            .res
            .as_ref()
            .unwrap()
            .tid
    );
    let process = current_process();
    let process_inner = process.inner_exclusive_access();
    let mutex = Arc::clone(process_inner.mutex_list[mutex_id].as_ref().unwrap());
    drop(process_inner);
    drop(process);
    lock_mutex(mutex, mutex_id)
}
/// mutex unlock syscall
pub fn sys_mutex_unlock(mutex_id: usize) -> isize {
    trace!(
        "kernel:pid[{}] tid[{}] sys_mutex_unlock",
        current_task().unwrap().process.upgrade().unwrap().getpid(),
        current_task()
            .unwrap()
            .inner_exclusive_access()
            .res
            .as_ref()
            .unwrap()
            .tid
    );
    let process = current_process();
    let process_inner = process.inner_exclusive_access();
    let mutex = Arc::clone(process_inner.mutex_list[mutex_id].as_ref().unwrap());
    drop(process_inner);
    drop(process);
    // 先在矩阵里归还（可能直接移交给队首等待者），再真正解锁
    release_in_detector(true, current_tid(), mutex_id);
    mutex.unlock();
    0
}
/// semaphore create syscall
pub fn sys_semaphore_create(res_count: usize) -> isize {
    trace!(
        "kernel:pid[{}] tid[{}] sys_semaphore_create",
        current_task().unwrap().process.upgrade().unwrap().getpid(),
        current_task()
            .unwrap()
            .inner_exclusive_access()
            .res
            .as_ref()
            .unwrap()
            .tid
    );
    let process = current_process();
    let mut process_inner = process.inner_exclusive_access();
    let id = if let Some(id) = process_inner
        .semaphore_list
        .iter()
        .enumerate()
        .find(|(_, item)| item.is_none())
        .map(|(id, _)| id)
    {
        process_inner.semaphore_list[id] = Some(Arc::new(Semaphore::new(res_count)));
        id
    } else {
        process_inner
            .semaphore_list
            .push(Some(Arc::new(Semaphore::new(res_count))));
        process_inner.semaphore_list.len() - 1
    };
    // 死锁检测：每个信号量是一类共有 res_count 个单位的资源，释放时移交给队首等待者
    if process_inner.deadlock_detect_enabled {
        process_inner
            .semaphore_detector
            .add_resource(res_count, true);
    }
    id as isize
}
/// semaphore up syscall
pub fn sys_semaphore_up(sem_id: usize) -> isize {
    trace!(
        "kernel:pid[{}] tid[{}] sys_semaphore_up",
        current_task().unwrap().process.upgrade().unwrap().getpid(),
        current_task()
            .unwrap()
            .inner_exclusive_access()
            .res
            .as_ref()
            .unwrap()
            .tid
    );
    let process = current_process();
    let process_inner = process.inner_exclusive_access();
    let sem = Arc::clone(process_inner.semaphore_list[sem_id].as_ref().unwrap());
    drop(process_inner);
    release_in_detector(false, current_tid(), sem_id);
    sem.up();
    0
}
/// semaphore down syscall
pub fn sys_semaphore_down(sem_id: usize) -> isize {
    trace!(
        "kernel:pid[{}] tid[{}] sys_semaphore_down",
        current_task().unwrap().process.upgrade().unwrap().getpid(),
        current_task()
            .unwrap()
            .inner_exclusive_access()
            .res
            .as_ref()
            .unwrap()
            .tid
    );
    let process = current_process();
    let process_inner = process.inner_exclusive_access();
    let sem = Arc::clone(process_inner.semaphore_list[sem_id].as_ref().unwrap());
    drop(process_inner);
    down_semaphore(sem, sem_id)
}
/// condvar create syscall
pub fn sys_condvar_create() -> isize {
    trace!(
        "kernel:pid[{}] tid[{}] sys_condvar_create",
        current_task().unwrap().process.upgrade().unwrap().getpid(),
        current_task()
            .unwrap()
            .inner_exclusive_access()
            .res
            .as_ref()
            .unwrap()
            .tid
    );
    let process = current_process();
    let mut process_inner = process.inner_exclusive_access();
    let id = if let Some(id) = process_inner
        .condvar_list
        .iter()
        .enumerate()
        .find(|(_, item)| item.is_none())
        .map(|(id, _)| id)
    {
        process_inner.condvar_list[id] = Some(Arc::new(Condvar::new()));
        id
    } else {
        process_inner
            .condvar_list
            .push(Some(Arc::new(Condvar::new())));
        process_inner.condvar_list.len() - 1
    };
    id as isize
}
/// condvar signal syscall
pub fn sys_condvar_signal(condvar_id: usize) -> isize {
    trace!(
        "kernel:pid[{}] tid[{}] sys_condvar_signal",
        current_task().unwrap().process.upgrade().unwrap().getpid(),
        current_task()
            .unwrap()
            .inner_exclusive_access()
            .res
            .as_ref()
            .unwrap()
            .tid
    );
    let process = current_process();
    let process_inner = process.inner_exclusive_access();
    let condvar = Arc::clone(process_inner.condvar_list[condvar_id].as_ref().unwrap());
    drop(process_inner);
    condvar.signal();
    0
}
/// condvar wait syscall
pub fn sys_condvar_wait(condvar_id: usize, mutex_id: usize) -> isize {
    trace!(
        "kernel:pid[{}] tid[{}] sys_condvar_wait",
        current_task().unwrap().process.upgrade().unwrap().getpid(),
        current_task()
            .unwrap()
            .inner_exclusive_access()
            .res
            .as_ref()
            .unwrap()
            .tid
    );
    let process = current_process();
    let process_inner = process.inner_exclusive_access();
    let condvar = Arc::clone(process_inner.condvar_list[condvar_id].as_ref().unwrap());
    let mutex = Arc::clone(process_inner.mutex_list[mutex_id].as_ref().unwrap());
    drop(process_inner);
    if deadlock_detect_enabled() {
        // 与 Condvar::wait 的流程相同，只是把两步加解锁都经过死锁检测的矩阵：
        // 先归还互斥锁再阻塞到条件变量上，被唤醒后走 lock_mutex 重新加锁
        let tid = current_tid();
        release_in_detector(true, tid, mutex_id);
        mutex.unlock();
        let mut inner = condvar.inner.exclusive_access();
        inner.wait_queue.push_back(current_task().unwrap());
        drop(inner);
        block_current_and_run_next();
        lock_mutex(mutex, mutex_id)
    } else {
        condvar.wait(mutex);
        0
    }
}
/// enable deadlock detection syscall
///
/// syscall ID：469。为当前进程开启（1）或关闭（0）死锁检测，参数非法时返回 -1。
/// 只对开启之后创建的互斥锁/信号量生效
pub fn sys_enable_deadlock_detect(enabled: usize) -> isize {
    trace!(
        "kernel:pid[{}] sys_enable_deadlock_detect {}",
        current_task().unwrap().process.upgrade().unwrap().getpid(),
        enabled
    );
    if enabled > 1 {
        return -1;
    }
    current_process().inner_exclusive_access().deadlock_detect_enabled = enabled == 1;
    0
}
