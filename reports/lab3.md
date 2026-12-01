# lab3 实验报告（ch5：进程管理）


## 功能总结

本章新增两个系统调用。`sys_spawn` 不走 fork+exec，而是直接用目标程序的 elf 建立一个全新地址空间：把 TCB 的构造函数改成"可带父进程"的通用版本，spawn 时以当前进程为 parent 创建子进程、挂进自己的 children 列表再加入就绪队列，省掉了 fork 那一整套地址空间复制。`sys_set_priority` 要求 prio ≥ 2，合法时把 TCB 的 `pass` 设为 `BIG_STRIDE / prio` 并返回 prio（极大优先级会把 pass 压到 0 导致该进程永不前进而独占 CPU，所以下限钳到 1）；调度器从 FIFO 改成 stride 调度：每次在就绪队列里暴力扫出 stride 最小的进程，被选中后 `stride += pass`。此外把 ch4 的 `sys_get_time`/`sys_mmap`/`sys_munmap`（惰性分配方案）移植到了新的进程结构上——关键改动是 fork 时只复制源地址空间里真正建了映射的页，惰性登记区在子进程里保持"已登记、未映射"，否则会对未映射页 unwrap 崩溃。

## 问答题

### 1. 8 位 stride 回绕后，轮到 p1 执行吗？

**不是，还是 p2。** p2.stride = 250，执行一个时间片后加上 pass=10 得到 260，在 8 bit 无符号整数里回绕成 4。此时调度器比较的是 255（p1）与 4（p2），按"stride 最小者优先"选到的仍是 p2——p2 明明已经比 p1 多跑了一段，却因为溢出"伪装"成了落后最多的进程。如果 p2 继续被选中，它的 stride 会一直在低位回绕，p1 可能长时间得不到调度，公平性被彻底破坏。

### 2. 为什么优先级 ≥ 2 时 STRIDE_MAX – STRIDE_MIN ≤ BigStride / 2

关键观察有两条：

- **全局最小 stride 只增不减。** 每次调度只把一个进程的 stride 变大，所以任意时刻所有 stride 的最小值 m 不会比之前更小。
- **优先级 ≥ 2 意味着 pass = BigStride / priority ≤ BigStride / 2。**

设当前 stride 最大的进程为 x，它的 stride 值 M 是在它**最近一次被调度**时确定的：按算法，被调度前它是当时的最小值 m′，调度后变成 M = m′ + pass_x ≤ m′ + BigStride / 2。从那一刻到现在，全局最小值只增不减，所以当前的最小值 m ≥ m′，于是

STRIDE_MAX – STRIDE_MIN = M − m ≤ (m′ + BigStride / 2) − m′ = BigStride / 2。

反过来看，若允许 priority = 1（pass = BigStride），一个进程一步就能从最小值跨到 m′ + BigStride，最大最小差可以达到整个 BigStride，回绕比较的安全性就没有保证了——这正是题目把下限定在 2 的原因。

### 3. 可回绕的 Stride 比较器

思路：不直接比较两个无符号数，而是比较它们的**回绕差值**。`(self.0.wrapping_sub(other.0))` 在硬件上等价于模 2^N 的减法；在"两者真实距离不超过 BigStride / 2（即半个周期）"的前提下，若 self 真实上更大，差值落在 [0, BigStride/2]，解释成有符号数为非负；若 self 真实上更小（哪怕发生了回绕），差值落在 [2^N − BigStride/2, 2^N − 1]，解释成有符号数为负。于是把差值强转成同宽度的有符号整数再与 0 比较即可：

```rust
use core::cmp::Ordering;

struct Stride(u64);

impl PartialOrd for Stride {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        // 模 2^64 的差值按有符号数解释：非负说明 self 更大（含相等，题目假设不会相等），
        // 负数说明 self 真实上更小——即使发生了回绕
        Some((self.0.wrapping_sub(other.0) as i64).cmp(&0))
    }
}

impl PartialEq for Stride {
    fn eq(&self, other: &Self) -> bool {
        false
    }
}
```

用题目 TIPS 验证（8 bit，BigStride = 255）：125 − 255 = −130，回绕成 126，按 i8 解释为 +126 > 0，所以 (125 < 255) == false ✓；129 − 255 = −126，回绕成 130，按 i8 解释为 −126 < 0，所以 (129 < 255) == true ✓。本次实现里调度器扫描最小值用的就是同一套 `wrapping_sub … as isize < 0` 判断，这样即便 stride 在极长时间后回绕，也不会破坏公平性。

## 设计说明与调试记录

**spawn 为什么比 fork+exec 便宜。** fork 要调用 `MemorySet::from_existed_user` 复制整个地址空间（还要逐页拷贝数据），exec 再把这份副本整体丢掉重建。spawn 直接 `MemorySet::from_elf` 一次到位，时间与父进程地址空间大小无关，也不存在"复制了一份马上就扔"的浪费。

**fork 与惰性 mmap 的冲突（本次真正踩到的坑）。** ch4 的 mmap 采用惰性分配：`sys_mmap` 只登记 vpn 区间，帧在首次访问缺页时补。模板里的 `from_existed_user` 是对每个 area 先 `push`（会把整个 vpn_range 立即建好映射）再逐页 `translate(vpn).unwrap()` 拷贝——碰到惰性区时，源地址空间里那些"登记了但还没访问"的页根本没有映射，`unwrap` 直接让内核 panic。改法是改成只遍历 `data_frames`：源空间里有物理帧的页才在子空间里 `map_one` 并拷贝，惰性区在子进程里原样保持"已登记、未映射"，之后访问同样走缺页补帧。顺带给堆的增长（`append_to`）加了"不与其他 area 重叠"的检查，防止 sbrk 把堆顶抬到惰性 mmap 区上时在 `PageTable::map` 的 assert 上崩掉。

**pass = 0 的边界。** `ch5_setprio` 会把优先级设成 `isize::MAX`，BIG_STRIDE / isize::MAX = 0。pass 为 0 意味着被调度后 stride 不增长，一旦它的 stride 是最小值就会被无限连续选中，其他进程全部饿死。虽然该测例设完就退出，这里还是把 pass 下限钳到了 1。

**Rust 所有权层面的两处修正。** `current_task().unwrap().inner_exclusive_access()` 返回的 `RefMut` 借用了前一步产生的临时 `Arc`，若用 `let` 绑定 `RefMut` 就会在语句末尾报 E0716（临时值被释放），需要先绑定 `Arc` 再借用；调度器里取出最小 stride 任务后先更新它的 stride 再返回 `Arc`，也要把 `RefMut` 放进块作用域里提前 drop，否则报 E0505（move out of borrowed）。

## 运行结果

本地 `make -C ci-user test CHAPTER=5`（QEMU 11.1.3，RustSBI 0.4.1）：`Test passed: 15/15`，含 ch2b/ch3/ch4 的前向兼容测例与 ch5_spawn0/spawn1/setprio。`ch5_stride` 六个优先级 5–10 的子进程在 4s 内的计数分别为 21232000 / 25903600 / 29921200 / 34483600 / 38203200 / 43973600，`count/prio` 落在 4244800–4397360 之间，max/min ≈ 1.04，满足 < 1.5 的公平性要求。ch4_mmap1/mmap2 两个测例按预期被内核以 Store/LoadPageFault 杀死（退出码 -2）。

## 荣誉准则

在完成本次实验的过程（含此前学习的过程）中，我曾分别与以下各位就（与本次实验相关的）以下方面做过交流，还在代码中对应的位置以注释形式记录了具体的交流对象及内容：

AI 编程助教（ZCode，GLM 模型）：本次实验的内核实现（sys_spawn、stride 调度与 sys_set_priority、ch4 惰性 mmap 方案向 ch5 进程结构的移植与 fork 适配）以及本报告的起草，均由 AI 助手在本人要求下完成，并由 AI 助手代为运行本地评测与提交；本人将在之后审阅全部代码与报告，并对最终提交的内容负责。

此外，我也参考了以下资料，还在代码中对应的位置以注释形式记录了具体的参考来源及内容：

rCore-Tutorial-Book-v3 教程（rcore-os.github.io）、LearningOS rCore-Tutorial-Guide 实验指导书（chapter5 练习）、课程作业仓库随附的上游代码（rCore-Tutorial-Code ch5 分支）与测例（rCore-Tutorial-Test），以及本人在 ch4 分支上完成的 mmap/munmap/get_time 实现。

3. 除上述已披露的 AI 辅助外，本次实验没有其他未披露的协助来源。
我清楚地知道，从以上方面获得的信息在一定程度上降低了实验难度，可能会影响起评分。

4. 我从未使用过他人的代码，不管是原封不动地复制，还是经过了某些等价转换。
我未曾也不会向他人（含此后各届同学）复制或公开我的实验代码，我有义务妥善保管好它们。
我提交至本实验的评测系统的代码，均无意于破坏或妨碍任何计算机系统的正常运转。
我清楚地知道，以上情况均为本课程纪律所禁止，若违反，对应的实验成绩将按"-100"分计。

## 实验反馈（optional）

工作量不大但有一个很好的隐性考点：fork 与惰性分配的冲突不在指导书里，只有在 ch5 上重新跑 ch4 测例时才会暴露。stride 问答题三问层层递进（现象 → 不变量 → 比较器），把"为什么优先级要 ≥ 2"讲得很清楚。一个可改进点：`ch5_stride` 的公平性标准（max/min < 1.5）写在指导书里，但官方检查器并不校验输出数值，只看进程是否正常退出，学生容易忽略自己调度器的比例是否真的正确。
