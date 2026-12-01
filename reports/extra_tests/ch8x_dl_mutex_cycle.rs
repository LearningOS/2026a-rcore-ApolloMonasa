#![no_std]
#![no_main]
#[macro_use]
extern crate user_lib;
use user_lib::*;
// 两个线程以相反顺序获取两把阻塞互斥锁（AB-BA 环），开启死锁检测后
// 预期：恰好有一个线程的第二次 lock 返回 -0xdead，另一个线程正常结束
const A: usize = 0;
const B: usize = 1;
const T1_HAS_A: usize = 0;
const T2_HAS_B: usize = 1;
unsafe fn worker(me: usize) -> ! {
    let (first, second, mine, other) = if me == 1 {
        (A, B, T1_HAS_A, T2_HAS_B)
    } else {
        (B, A, T2_HAS_B, T1_HAS_A)
    };
    assert_eq!(mutex_lock(first), 0);
    semaphore_up(mine);
    assert_eq!(semaphore_down(other), 0);
    let r = mutex_lock(second);
    if r == -0xdead {
        println!("thread {} detected deadlock", me);
        mutex_unlock(first);
        exit(-1);
    }
    assert_eq!(r, 0);
    mutex_unlock(second);
    mutex_unlock(first);
    exit(0);
}
#[no_mangle]
pub fn main() -> i32 {
    enable_deadlock_detect(true);
    assert_eq!(semaphore_create(0) as usize, T1_HAS_A);
    assert_eq!(semaphore_create(0) as usize, T2_HAS_B);
    assert_eq!(mutex_blocking_create() as usize, A);
    assert_eq!(mutex_blocking_create() as usize, B);
    let t1 = thread_create(worker as usize, 1) as usize;
    let t2 = thread_create(worker as usize, 2) as usize;
    let c1 = waittid(t1);
    let c2 = waittid(t2);
    assert!((c1 == 0) != (c2 == 0), "expected exactly one rejected thread, got {} {}", c1, c2);
    assert!(c1 == 0 || c1 == -1);
    assert!(c2 == 0 || c2 == -1);
    println!("extra mutex cycle OK!");
    0
}
