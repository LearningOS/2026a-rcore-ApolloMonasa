//! Per-process deadlock detection based on the Banker's algorithm.
//!
//! mutex 与 semaphore 两类资源分别用独立的 [`DeadlockDetector`] 检测，
//! 不考虑二者（以及 sleep/waittid/condvar）混合使用导致的死锁。
//!
//! 记号：m 类资源、n 个线程（按 tid 索引）
//! - `available[j]`   Available ：第 j 类资源当前可用的数量
//! - `allocation[i][j]` Allocation ：线程 i 已分得的第 j 类资源数量
//! - `need[i][j]`     Need ：线程 i 正在等待（尚未分得）的第 j 类资源数量
//!
//! 一次申请若能立即满足就直接记账；否则先记入 `need` 再跑安全性算法：
//! 处于安全状态才允许线程真的去阻塞等待，否则判定为死锁并回滚这次申请。

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

/// 一次资源申请经检测后的结论
#[derive(Debug, PartialEq, Eq, Copy, Clone)]
pub enum Acquire {
    /// 资源有空余，已经记到申请者名下（自旋锁除外，见 [`DeadlockDetector::confirm`]）
    Granted,
    /// 需要等待，但系统仍处于安全状态，可以放心阻塞
    Wait,
    /// 这次申请会把系统带入不安全状态（会死锁），应当拒绝
    Deadlock,
}

/// 银行家算法所需的数据结构与安全性检查
#[derive(Default)]
pub struct DeadlockDetector {
    /// 每类资源的总数，用来给 available 封顶
    total: Vec<usize>,
    /// Available 向量
    available: Vec<usize>,
    /// Allocation 矩阵，按 tid 索引
    allocation: Vec<Vec<usize>>,
    /// Need 矩阵，按 tid 索引
    need: Vec<Vec<usize>>,
    /// 每类资源的等待队列（tid，按申请先后）。释放时资源交给队首线程，
    /// 与 `MutexBlocking`/`Semaphore` 自身的 FIFO 语义保持一致
    wait_queue: Vec<VecDeque<usize>>,
    /// 该类资源是否“释放时直接移交队首等待者”：
    /// 阻塞互斥锁与信号量是；自旋锁不是（谁先抢到算谁的）
    handover: Vec<bool>,
}

impl DeadlockDetector {
    /// 新建一个空的检测器
    pub fn new() -> Self {
        Self::default()
    }

    /// 新建一类资源，总数为 `total`。在 mutex/semaphore create 时调用
    pub fn add_resource(&mut self, total: usize, handover: bool) {
        self.total.push(total);
        self.available.push(total);
        self.wait_queue.push(VecDeque::new());
        self.handover.push(handover);
        for row in self.allocation.iter_mut() {
            row.push(0);
        }
        for row in self.need.iter_mut() {
            row.push(0);
        }
    }

    /// 已登记的资源类数
    pub fn resource_count(&self) -> usize {
        self.total.len()
    }

    /// 该类资源是否“释放时直接移交队首等待者”（自旋锁返回 false）
    pub fn is_handover(&self, res: usize) -> bool {
        res < self.handover.len() && self.handover[res]
    }

    /// 保证 tid 号线程在矩阵里有一行
    fn ensure_thread(&mut self, tid: usize) {
        while self.allocation.len() <= tid {
            self.allocation.push(vec![0; self.total.len()]);
            self.need.push(vec![0; self.total.len()]);
        }
    }

    /// 线程 tid 申请一个单位的资源 res。
    /// `res` 尚未登记（检测是在它创建之后才开启的）时不做检测，直接视为 Granted
    pub fn acquire(&mut self, tid: usize, res: usize) -> Acquire {
        if res >= self.total.len() {
            return Acquire::Granted;
        }
        self.ensure_thread(tid);
        if self.available[res] > 0 {
            // 移交型资源：立刻记到申请者名下；自旋锁推迟到真正拿到锁后 confirm
            if self.handover[res] {
                self.available[res] -= 1;
                self.allocation[tid][res] += 1;
            }
            return Acquire::Granted;
        }
        // 没有空余：先假设它进入等待，再检查系统是否仍然安全
        self.need[tid][res] += 1;
        self.wait_queue[res].push_back(tid);
        // 资源总数为 0（初值 0 的同步信号量）：等待的是别的线程将来的 up，
        // 银行家算法并不知道会有单位凭空出现，这种情况不做安全性判定
        if self.total[res] == 0 || self.is_safe() {
            Acquire::Wait
        } else {
            // 回滚这次申请，调用方不得真的去阻塞
            self.need[tid][res] -= 1;
            self.wait_queue[res].pop_back();
            Acquire::Deadlock
        }
    }

    /// 自旋锁的持有者在 `lock()` 真正返回后调用，把资源记到它名下
    pub fn confirm(&mut self, tid: usize, res: usize) {
        if res >= self.total.len() {
            return;
        }
        self.ensure_thread(tid);
        if self.need[tid][res] > 0 {
            self.need[tid][res] -= 1;
            if let Some(pos) = self.wait_queue[res].iter().position(|t| *t == tid) {
                self.wait_queue[res].remove(pos);
            }
        }
        self.allocation[tid][res] += 1;
        self.available[res] = self.available[res].saturating_sub(1);
    }

    /// 线程 tid 归还一个单位的资源 res
    pub fn release(&mut self, tid: usize, res: usize) {
        if res >= self.total.len() {
            return;
        }
        self.ensure_thread(tid);
        if self.allocation[tid][res] > 0 {
            self.allocation[tid][res] -= 1;
        } else {
            // 没持有却 up（例如初值为 0、专门用来发同步信号的信号量）：
            // 真实计数凭空多了一个单位，模型里也要相应增加总数，否则 available
            // 会被总数截断而与真实计数不一致
            self.total[res] += 1;
        }
        self.available[res] += 1;
        // 移交型资源：直接交给等待最久的那位，与原语的 FIFO 唤醒顺序一致
        if self.handover[res] {
            if let Some(waiter) = self.wait_queue[res].pop_front() {
                self.need[waiter][res] -= 1;
                self.allocation[waiter][res] += 1;
                self.available[res] -= 1;
            }
        }
    }

    /// 线程退出：清掉它在矩阵里的记录。
    /// 它持有的资源并不归还——原语本身并不知道线程退出了，这些单位在真实计数里同样已经丢失
    pub fn remove_thread(&mut self, tid: usize) {
        if tid >= self.allocation.len() {
            return;
        }
        for res in 0..self.total.len() {
            if self.need[tid][res] > 0 {
                if let Some(pos) = self.wait_queue[res].iter().position(|t| *t == tid) {
                    self.wait_queue[res].remove(pos);
                }
            }
            self.allocation[tid][res] = 0;
            self.need[tid][res] = 0;
        }
    }

    /// 安全性算法：Work 从 Available 出发，反复找出 Need <= Work 且未完成的线程，
    /// 让它“运行到结束”并回收其 Allocation；全部线程都能完成即为安全状态
    fn is_safe(&self) -> bool {
        let m = self.total.len();
        let mut work = self.available.clone();
        let mut finish = vec![false; self.allocation.len()];
        let mut progress = true;
        while progress {
            progress = false;
            for i in 0..finish.len() {
                if !finish[i] && (0..m).all(|j| self.need[i][j] <= work[j]) {
                    for j in 0..m {
                        work[j] += self.allocation[i][j];
                    }
                    finish[i] = true;
                    progress = true;
                }
            }
        }
        finish.iter().all(|f| *f)
    }
}
