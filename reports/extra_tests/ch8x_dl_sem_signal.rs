#![no_std]
#![no_main]
#[macro_use]
extern crate user_lib;
use user_lib::*;
// 开启死锁检测时，初值为 0 的信号量先 up 后 down（同步信号用法）仍能正常工作
const SEM_SYNC: usize = 0;
unsafe fn first() -> ! {
    sleep_blocking(10);
    println!("first work and wakeup second");
    semaphore_up(SEM_SYNC);
    exit(0)
}
unsafe fn second() -> ! {
    println!("second need to wait first");
    // 必须真的阻塞等到 first 的 up 之后才返回 0，而不是被检测器拒绝
    assert_eq!(semaphore_down(SEM_SYNC), 0);
    println!("second can work now");
    exit(0)
}
#[no_mangle]
pub fn main() -> i32 {
    enable_deadlock_detect(true);
    assert_eq!(semaphore_create(0) as usize, SEM_SYNC);
    let threads = [
        thread_create(first as usize, 0),
        thread_create(second as usize, 0),
    ];
    for t in threads.iter() {
        assert_eq!(waittid(*t as usize), 0);
    }
    // 两个线程都已退出、计数为 0：此时直接 down 会是真的自死锁，检测器应拒绝；
    // 先由主线程 up（并未持有，纯信号）再 down，则应被正常放行
    assert_eq!(semaphore_down(SEM_SYNC), -0xdead);
    semaphore_up(SEM_SYNC);
    assert_eq!(semaphore_down(SEM_SYNC), 0);
    println!("extra sem signal OK!");
    0
}
