#![no_std]

pub use hubris_monolith_macros::{kernel_init, task, task_id};
pub use megabin::{shared_static, task_tls};

#[doc(hidden)]
pub use megabin as __megabin;

/// Configuration returned from the user's `#[kernel_init]` function and passed
/// across the userspace/kernel boundary into `kern::startup::start_kernel`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct KernelConfig {
    /// CPU cycles per kernel tick (typically CPU_HZ / 1000 for 1 ms ticks).
    pub tick_divisor: u32,
}

unsafe extern "C" {
    static __hubris_num_tasks: u8;
}

/// Returns the total number of tasks in the Hubris image (resolved at link time).
#[inline(always)]
pub fn num_tasks() -> usize {
    (&raw const __hubris_num_tasks) as usize
}
