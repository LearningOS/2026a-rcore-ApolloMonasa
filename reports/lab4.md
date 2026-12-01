# lab4 实验报告（ch6：文件系统与 I/O 重定向，含 ch7 问答）


## 功能总结

本章实现三个系统调用。`sys_linkat` 在根目录下新建一个指向已有 inode 的目录项并把该 inode 的 `nlink` 加一；`sys_unlinkat` 删除目录项、`nlink` 减一，减到 0 时回收文件的全部数据块与 inode 本身（若仍有进程打开着该文件，则推迟到最后一个 fd 关闭时再回收）；`sys_fstat` 通过 fd 取出 inode 号、类型与硬链接数写回用户态。为此在 easy-fs 的 `DiskInode` 里增加了 `nlink` 字段，给 vfs 层 `Inode` 加了 `link`/`unlink`/`free`，并给 `EasyFileSystem` 加了 inode 编号反查与回收。被删掉的目录项以"墓碑"（整项清零）方式保留，新建文件时优先复用空槽位。此外把 ch5 的 spawn/stride/mmap 等移植了过来，spawn 改为从文件系统读程序。

## 问答题（ch6）

### root inode 起着什么作用？如果 root inode 中的内容损坏了，会发生什么？

**作用**：easy-fs 没有“路径树”，只有根目录下的一层文件；root inode（编号固定为 0，位置由超级块里的 `inode_bitmap_blocks` 直接算出）是**整个文件系统里唯一能被“按位置”访问到的 inode**，其余所有 inode 都只能通过目录项里的 `inode_id` 间接找到。它的数据块就是根目录的目录项表（`DirEntry { name, inode_id }`，每项 32 字节，`size / DIRENT_SZ` 即文件个数）。内核里的 `ROOT_INODE.ls()`（启动时列 APPS）、`find`/`create`/`link`/`unlink` 全部从它出发，`sys_exec`/`sys_spawn` 加载程序也要先经它把文件名翻译成 inode。

**损坏后果**：取决于坏在哪一部分，但都会让文件系统“有数据却找不到”：

- 若坏的是目录项表（数据块里的 name/inode_id）：对应文件按名字找不到了——`find` 返回 None，`open`/`exec` 失败；若 name 被改坏而 inode_id 还在，可能出现“名字对不上内容”；若 `inode_id` 被改成越界值，`get_disk_inode_pos` 会算出一个落在数据区甚至超级块上的位置，把它当 `DiskInode` 解析（`size`、块指针全是垃圾），后续 `read_at` 拿垃圾块号去 `get_block_cache`，轻则读到乱码，重则内核 panic。因为 initproc 本身也是根目录下的一个文件，root inode 一坏，**系统连用户程序都加载不起来**，表现为开机列不出 APPS 或直接崩溃。
- 若坏的是 `size` 字段：`ls`/`find` 会按错误的项数扫描，把数据块之外的内容当目录项读（越界读或 panic），或者漏掉一部分文件。
- 若坏的是 `direct[]` 块指针：目录项表读到了别的文件的数据块，同样是一堆假目录项。

关键在于：即使所有文件的数据和 inode 都完好，只要目录项 → inode 的这张映射表没了，文件就**无法通过名字被访问**；而且 inode 位图里它们仍标记为“已分配”，`create` 也不会复用，等于永久泄漏。

## 问答题（ch7）

### 1. 举出使用 pipe 的一个实际应用的例子

最常见的是 shell 里的管道线，例如 `ps aux | grep nginx`、`cat access.log | awk '{print $1}' | sort | uniq -c | sort -rn`。shell 为 `|` 两侧的命令 `pipe()` 出一对读写端，把左进程的 stdout 重定向到写端、右进程的 stdin 重定向到读端，然后 `fork+exec` 两个程序；左进程的输出流进管道，右进程立刻能读到，两个进程无需知道对方的存在，也不需要中间临时文件。另一个例子是编译/数据处理管线，如 `curl -s url | tar xz`、`zcat big.log.gz | grep ERROR | wc -l`：每一段都是只管“从 stdin 读、往 stdout 写”的小工具，靠管道拼成复杂任务。

### 2. 如何使用 cat 和 wc 完成一个文件的行数统计

`cat file.txt | wc -l`：`cat` 把文件内容原样写到 stdout，而 stdout 已被重定向为管道写端；`wc` 从 stdin（管道读端）读到全部内容，统计其中换行符 `\n` 的个数并输出。`cat` 写完后关闭写端退出，`wc` 读到 EOF（返回 0）后打印结果。严格说单独一条 `wc -l < file.txt`（输入重定向）就够了，这里用 `cat` 只是演示“生产者—消费者”经管道协作的方式；若文件不含结尾换行符，两种方式都只会统计到 `\n` 的个数而不是直观意义上的“行数”。

### 3. 为每一对进程建立管道非常繁琐，请设计一个更易用的多进程通信机制

管道的痛点：它是匿名的，只能在创建它的进程及其 fork 出来的后代之间通过继承 fd 使用；两个无亲缘关系的进程想通信，得借助文件系统传递 fd；而且一个管道只服务“一写多读/多写一读”的一组进程，n 个进程两两互通需要 n(n-1)/2 个管道。下面是一个面向多进程的**命名消息通道（message channel）**设计：

**核心对象**：内核维护一张全局通道表 `name -> Channel`，每个 `Channel` 包含一个定长的消息队列（每条消息自带边界，不像管道那样是无格式字节流）、等待队列，以及所有者与权限位。通道在内核里持久存在（或作为特殊文件出现在文件系统中），任何进程只要知道名字就能使用，不需要亲缘关系或 fd 传递。

**系统调用**：

- `channel_create(name, capacity, mode)`：创建通道并成为所有者；`channel_open(name)` / `channel_close(id)`：按名字打开，得到一个通道描述符（可复用 fd 表）。
- `channel_send(id, buf, flags)`：投递一条消息，队列满时默认阻塞（或 `NONBLOCK` 立即返回 `-EAGAIN`），成功后唤醒读等待队列。
- `channel_recv(id, buf)`: 取出一条消息，队列空时阻塞，被唤醒后重新竞争。
- `channel_subscribe(id, event)` / `channel_poll(ids, timeout)`：一个进程可以同时打开多个通道，并用一次 `poll` 等待“任一通道有消息”，避免为每个对端各开一个线程去阻塞读。

**可选项**：通道允许“一对多广播”（多个订阅者各收到一份拷贝，内核用引用计数管理消息缓冲区，直到最后一个订阅者读完才释放）与“请求—应答”模式（消息头带目的 pid 与序号，内核按 pid 投递，等价于每进程一个信箱，这就是 rCore ch7 扩展里的 mail_read/mail_write 思路）。

**与管道对比**：命名通道把“建立连接”从“继承 fd”变成了“约定名字”，把 n×n 条管道压缩成 n 个（或更少的）通道，并保留消息边界、支持一对多与多路复用，进程数增加时复杂度是线性的。代价是内核要多维护一张通道表和等待队列，并需要处理所有者退出后的通道回收问题——这些正对应本课程在 ch8 里要实现的阻塞/唤醒与同步原语。

## 设计说明与调试记录

**硬链接落在哪一层。** 硬链接的本质是“两个目录项指向同一个磁盘 inode”，所以 `nlink` 必须是磁盘上的持久状态：给 `DiskInode` 加 `nlink: u32`（`initialize` 时置 1，此时结构体从 128 字节变成 132 字节，每块 512B 从放 4 个 inode 变成放 3 个，镜像由同一份 easy-fs 代码打包，内核与 `easy-fs-fuse` 自然一致）。内核侧对 fd 表里的 `Arc<dyn File>` 增加 `fstat()` 一项，`OSInode` 实现它、`Stdin/Stdout` 用默认的 None。

**目录项删除：墓碑而不是搬移。** 删除目录中第 i 项可以“后面的全部前移 + 把目录 size 减 32”，但要处理目录数据块刚好空出一整块时的块回收。我选择更简单稳妥的做法：把整个 `DirEntry`（28 字节 name + 4 字节 inode_id）清零当作墓碑——`find_inode_id` 比较名字时永远不会匹配空名，`ls` 跳过空项，`create`/`link` 先用 `find_empty_slot` 找空槽位复用、找不到才在末尾追加。于是 `ch6_file3` 那种反复创建/删除同一文件的负载不会让目录无限增长（10 轮之后目录里仍然只有 1 个墓碑槽位被反复利用）。

**已 unlink 但仍被打开的文件。** `ch6_file2` 是先 `close` 再 `unlink`，但真实场景里常见“先 unlink、后继续读写”（很多临时文件就是这么用的）。如果 unlink 时 `nlink` 归零就立刻释放 inode 和数据块，已打开的 fd 之后写数据会写进可能已被别的文件复用的块里，造成数据交叉。所以内核 `fs/inode.rs` 里维护了一张**打开表** `(inode_id, Arc<Inode>, 打开计数)`：`open_file` 每产生一个新的 `OSInode` 就计数加一，`impl Drop for OSInode` 时减一；`sys_unlinkat` 发现 `nlink == 0` 且该 inode 不在表中就立刻 `free()`，否则推迟到最后一个 `OSInode` 被 drop（fd 关闭）时在 `untrack_inode` 里释放。fork 复制 fd 表只是多了一份 `Arc<OSInode>`，不会多计一次。

**用户态测试 easy-fs。** 按指导书的建议在 `easy-fs-fuse/src/main.rs` 里加了一个 `link_unlink_test`，直接在主机上跑 easy-fs：验证两个名字拿到同一个 inode 号、`nlink` 2→1→0、`unlink` 后另一个名字仍能读到 3000 字节内容、`free` 之后 `ls` 为空、墓碑槽位被新文件复用（`ls` 顺序变为 `f0, new, f2, f3`）以及回收的 inode 编号被位图按“最低空闲位”重新分配。调试时发现它和原有的 `efs_test` 并行跑会互相干扰——easy-fs 的块缓存管理器只按块号索引、不区分块设备，两个镜像共用一个全局缓存——所以要用 `cargo test -- --test-threads=1` 串行跑。

**30 秒超时与 QEMU 版本。** 第一次跑官方检查器得到 30/31，唯一没过的 `ch6_file3` 输出停在第 5 轮迭代、没有任何报错——这是检查器 `timeout --foreground 30s` 把 QEMU 杀掉了。给每行输出打上主机时间戳后发现：`ch6_file3` 之前的全部测例只用了约 7 秒，而 `ch6_file3` 一个测例在本机 QEMU 11.1.3 下要 48 秒（每轮 4.8 秒，写 157KB 再 unlink 回收 300 多个块，全是 virtio 块 I/O）。按课程 Dockerfile 在 ubuntu:24.04 容器里装上与 CI 相同的 QEMU 8.2.2 重跑，**同一个内核、同一份镜像全程只要约 7 秒**。结论是这是 QEMU 11 的 virtio-blk 在 TCG 下单次 I/O 延迟明显变大造成的，与内核实现无关；为了在本机也能完整走一遍官方检查器，我做了一个 `qemu-system-riscv64` 包装脚本放在 PATH 前面，把调用转发到容器里的 8.2.2。

## 运行结果

- `cd easy-fs-fuse && cargo test -- --test-threads=1`：`efs_test` 与 `link_unlink_test` 均 ok。
- 官方检查器 `make -C ci-user test CHAPTER=6`（QEMU 8.2.2，RustSBI 0.4.1）：`Test passed: 31/31`，包含 ch2b/ch3/ch4/ch5 的前向兼容测例、`ch6b_filetest_simple`、`ch6_file0`–`ch6_file3`；`ch4_mmap1`/`ch4_mmap2`/`ch4b_sbrk` 按预期被内核杀死（退出码 -2）且没有输出 `Test sbrk failed!`。

## 荣誉准则

在完成本次实验的过程（含此前学习的过程）中，我曾分别与以下各位就（与本次实验相关的）以下方面做过交流，还在代码中对应的位置以注释形式记录了具体的交流对象及内容：

AI 编程助教（ZCode，GLM 模型）：本次实验的内核与 easy-fs 实现（`nlink` 字段、目录项墓碑复用、`link`/`unlink`/`free`、打开表与延迟释放、`sys_fstat`/`sys_linkat`/`sys_unlinkat`、ch5 系统调用向 ch6 的移植）、用户态测试 `link_unlink_test` 的编写、30 秒超时的定位以及本报告的起草，均由 AI 助手在本人要求下完成，并由 AI 助手代为运行本地评测与提交；本人将在之后审阅全部代码与报告，并对最终提交的内容负责。

此外，我也参考了以下资料，还在代码中对应的位置以注释形式记录了具体的参考来源及内容：

rCore-Tutorial-Book-v3 教程（rcore-os.github.io）、LearningOS rCore-Tutorial-Guide 实验指导书（chapter6/chapter7 练习）、课程作业仓库随附的上游代码（rCore-Tutorial-Code ch6 分支）与测例（rCore-Tutorial-Test）、课程仓库的 Dockerfile（QEMU 8.2.2 版本约束），以及本人在 ch5 分支上的实现。

3. 除上述已披露的 AI 辅助外，本次实验没有其他未披露的协助来源。
我清楚地知道，从以上方面获得的信息在一定程度上降低了实验难度，可能会影响起评分。

4. 我从未使用过他人的代码，不管是原封不动地复制，还是经过了某些等价转换。
我未曾也不会向他人（含此后各届同学）复制或公开我的实验代码，我有义务妥善保管好它们。
我提交至本实验的评测系统的代码，均无意于破坏或妨碍任何计算机系统的正常运转。
我清楚地知道，以上情况均为本课程纪律所禁止，若违反，对应的实验成绩将按"-100"分计。

## 实验反馈（optional）

这一章的设计题很有意思：硬链接把“文件名”和“文件本体”彻底解耦，实现时会把 inode、目录项、位图三者的关系全部串一遍。两个建议：一是检查器对 ch6 的 30 秒超时对 QEMU 版本非常敏感，指导书/README 已强调 8.2.x，但像本机这样装了新版 QEMU 的环境会得到一个没有任何报错信息的“截断式”失败，可以在检查器超时时打印一句提示；二是“unlink 已打开的文件”这种情况测例没有覆盖，而它恰恰是体现 inode 引用计数意义的地方，值得加一个测例。
