#![no_std]

extern crate userlib;

use hubris_monolith::{KernelConfig, kernel_init};

mod tasks;

#[kernel_init]
fn board_init() -> KernelConfig {
    // TODO: Configure clocks, peripherals, and early board setup here.
    KernelConfig {
        // Assuming a 48 MHz CPU with 1 ms kernel ticks.
        tick_divisor: 48_000,
    }
}
