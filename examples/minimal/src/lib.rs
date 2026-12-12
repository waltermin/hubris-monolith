#![no_std]

use hubris_monolith::{KernelConfig, kernel_init, task, task_id};

#[kernel_init]
fn board_init() -> KernelConfig {
    // this function is called before the kernel starts
    // you should configure clocks, peripherals, and do other setup here

    let a = task_id!("hello");

    KernelConfig {
        tick_divisor: 25_000,
    }
}

#[task(name = "hello", priority = 1, stack = 1024, start = true)]
fn hello() -> ! {
    // your task code goes here!

    todo!();
}

#[task(name = "idle", priority = "idle", stack = 256, start = true)]
fn idle() -> ! {
    // hubris always requires an idle task to exist
    // implement it by creating a task with priority="idle"

    loop {
        cortex_m::asm::wfi();
    }
}
