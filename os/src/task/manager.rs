//!Implementation of [`TaskManager`]
use super::TaskControlBlock;
use crate::sync::UPSafeCell;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use lazy_static::*;
///A array of `TaskControlBlock` that is thread-safe
pub struct TaskManager {
    ready_queue: VecDeque<Arc<TaskControlBlock>>,
}

/// stride 比较器：按无符号回绕语义判断 a 是否"小于" b。
/// 只要所有进程满足 STRIDE_MAX - STRIDE_MIN <= BIG_STRIDE / 2（优先级 >= 2 时成立），
/// 即使 stride 回绕，(a - b) 作为有符号数也仍然给出正确的大小关系
fn stride_less_than(a: usize, b: usize) -> bool {
    (a.wrapping_sub(b) as isize) < 0
}

/// A stride scheduler: each time pick the task with the smallest stride.
impl TaskManager {
    ///Creat an empty TaskManager
    pub fn new() -> Self {
        Self {
            ready_queue: VecDeque::new(),
        }
    }
    /// Add process back to ready queue
    pub fn add(&mut self, task: Arc<TaskControlBlock>) {
        self.ready_queue.push_back(task);
    }
    /// Take the process with the minimum stride out of the ready queue,
    /// then advance its stride by its own pass
    pub fn fetch(&mut self) -> Option<Arc<TaskControlBlock>> {
        if self.ready_queue.is_empty() {
            return None;
        }
        // 测例规模很小，暴力扫一遍找最小值即可
        let mut min_idx = 0;
        let mut min_stride = self.ready_queue[0].inner_exclusive_access().stride;
        for i in 1..self.ready_queue.len() {
            let stride = self.ready_queue[i].inner_exclusive_access().stride;
            if stride_less_than(stride, min_stride) {
                min_stride = stride;
                min_idx = i;
            }
        }
        let task = self.ready_queue.remove(min_idx)?;
        // ++ temporarily access coming task PCB exclusively
        {
            let mut task_inner = task.inner_exclusive_access();
            task_inner.stride = task_inner.stride.wrapping_add(task_inner.pass);
        }
        // ++ release coming task PCB
        Some(task)
    }
}

lazy_static! {
    /// TASK_MANAGER instance through lazy_static!
    pub static ref TASK_MANAGER: UPSafeCell<TaskManager> =
        unsafe { UPSafeCell::new(TaskManager::new()) };
}

/// Add process to ready queue
pub fn add_task(task: Arc<TaskControlBlock>) {
    //trace!("kernel: TaskManager::add_task");
    TASK_MANAGER.exclusive_access().add(task);
}

/// Take a process out of the ready queue
pub fn fetch_task() -> Option<Arc<TaskControlBlock>> {
    //trace!("kernel: TaskManager::fetch_task");
    TASK_MANAGER.exclusive_access().fetch()
}
