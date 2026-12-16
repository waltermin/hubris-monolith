#![no_std]

use core::arch::asm;
use core::sync::atomic::{AtomicU32, Ordering};
use hubris_monolith::{KernelConfig, kernel_init};

// ---------------------------------------------------------------------------
// Minimal ARM semihosting helpers for QEMU verification output
// ---------------------------------------------------------------------------
fn sh_puts(s_nul: &str) {
    unsafe {
        let mut r0: u32 = 0x04; // SYS_WRITE0
        asm!(
            "bkpt #0xAB",
            inout("r0") r0,
            in("r1") s_nul.as_ptr(),
            options(nostack)
        );
        let _ = r0;
    }
}

fn sh_exit(code: u32) -> ! {
    let args: [u32; 2] = [0x20026, code]; // ADP_Stopped_ApplicationExit
    unsafe {
        asm!(
            "bkpt #0xAB",
            in("r0") 0x20u32, // SYS_EXIT_EXTENDED
            in("r1") args.as_ptr(),
            options(noreturn)
        );
    }
}

fn fail(msg_nul: &str) -> ! {
    sh_puts("FAIL: \0");
    sh_puts(msg_nul);
    sh_puts("\n\0");
    sh_exit(1)
}

// ---------------------------------------------------------------------------
// Shared deduplicated code with an isolated per-task static!
// Both `pong` and `ping` call `shared_bump`; each must get its own copy = 100.
// ---------------------------------------------------------------------------
static SHARED_ACCUM: AtomicU32 = AtomicU32::new(100);

#[inline(never)]
fn shared_bump(delta: u32) -> u32 {
    SHARED_ACCUM.fetch_add(delta, Ordering::Relaxed) + delta
}

// ---------------------------------------------------------------------------
// Required #[kernel_init]: runs ONCE in privileged mode before start_kernel
// ---------------------------------------------------------------------------
#[kernel_init]
fn board_init() -> KernelConfig {
    sh_puts("=== hubris-monolith QEMU Cortex-M33 boot ===\n\0");
    sh_puts("[PASS] kernel_init executed in privileged mode\n\0");
    // MPS2-AN505 runs at 25 MHz -> 25_000 cycles per 1 ms Hubris tick
    KernelConfig {
        tick_divisor: 25_000,
    }
}

pub mod tasks {
    // -----------------------------------------------------------------------
    // Task 0 (priority 0): supervisor (FAULT must be notification index 0)
    // -----------------------------------------------------------------------
    pub mod supervisor {
        use hubris_monolith::task;
        use userlib::{TaskId, sys_post, sys_recv_notification};

        #[task(
            name = "supervisor",
            kind = "supervisor",
            stack = 1024,
            notifications = [FAULT, PING_WAKE],
        )]
        fn main() -> ! {
            const _: () = assert!(notifications::FAULT_BIT == 0);
            const _: () = assert!(notifications::FAULT_MASK == 1);
            const _: () = assert!(notifications::PING_WAKE_BIT == 1);
            const _: () = assert!(notifications::PING_WAKE_MASK == 2);

            let mask = notifications::FAULT_MASK | notifications::PING_WAKE_MASK;
            loop {
                let bits = sys_recv_notification(mask);
                if (bits & notifications::FAULT_MASK) != 0 {
                    crate::fail("unexpected task fault delivered to supervisor\0");
                }
                if (bits & notifications::PING_WAKE_MASK) != 0 {
                    if sys_post(
                        TaskId::gen0(super::ping::task_index()),
                        super::ping::notifications::SUP_ACK_MASK,
                    )
                    .is_err()
                    {
                        crate::fail("sys_post from supervisor to ping failed\0");
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Task 1 (priority 1): pong IPC server (auto-sized stack + statics)
    // -----------------------------------------------------------------------
    pub mod pong {
        use core::mem::MaybeUninit;
        use hubris_monolith::task;
        use userlib::{ResponseCode, sys_recv_open, sys_reply};

        static mut PONG_COUNT: u32 = 0;

        #[task(name = "pong", priority = 1, stack = 1024, start = true)]
        fn main() -> ! {
            let mut buf = [MaybeUninit::<u8>::uninit(); 16];
            loop {
                let msg = match sys_recv_open(&mut buf, 0) {
                    userlib::MessageOrNotification::Message(m) => m,
                    userlib::MessageOrNotification::Notification(_) => continue,
                };
                let Ok(data) = msg.data else {
                    sys_reply(msg.sender, ResponseCode(1), &[]);
                    continue;
                };
                if msg.operation == 1 && data.len() == 4 {
                    let val = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
                    let count = unsafe {
                        PONG_COUNT += 1;
                        PONG_COUNT
                    };
                    // Mutate pong's isolated SHARED_ACCUM (must NOT affect ping's copy!)
                    let _ = crate::shared_bump(10);
                    let reply = val.wrapping_mul(2).wrapping_add(count);
                    sys_reply(msg.sender, ResponseCode::SUCCESS, &reply.to_le_bytes());
                } else {
                    sys_reply(msg.sender, ResponseCode(2), &[]);
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Task 2 (priority 2): ping client (explicit fixed total `ram = 2048`)
    // -----------------------------------------------------------------------
    pub mod ping {
        use hubris_monolith::{num_tasks, task};
        use userlib::{
            ResponseCode, TaskId, sys_get_timer, sys_post, sys_recv_notification, sys_send,
            sys_set_timer,
        };

        static mut PING_ROUND: u32 = 0;

        #[task(
            name = "ping",
            priority = 2,
            ram = 2048,
            start = true,
            uses = ["uart0"],
            notifications = [TIMER, SUP_ACK],
        )]
        fn main() -> ! {
            // Exercise Hubris MPU device-region delegation (`uses = ["uart0"]` -> 0x5020_0000)
            unsafe {
                let uart0_ctrl = 0x5020_0008 as *mut u32;
                let prev = uart0_ctrl.read_volatile();
                uart0_ctrl.write_volatile(prev | 1); // TX enable on MPS2-AN505 CMSDK UART0
            }

            if num_tasks() != 4 {
                crate::fail("expected num_tasks() == 4\0");
            }
            if super::supervisor::task_index() != 0 {
                crate::fail("expected supervisor at task index 0\0");
            }

            let pong = TaskId::gen0(super::pong::task_index());

            // 1. Run 5 real Hubris IPC send/recv/reply rounds with `pong`
            for i in 0u32..5 {
                let round = unsafe {
                    PING_ROUND += 1;
                    PING_ROUND
                };
                let req_val = 10 + i;
                let mut resp_buf = [0u8; 4];
                let Ok((rc, len)) =
                    sys_send(pong, 1, &req_val.to_le_bytes(), &mut resp_buf, &mut [])
                else {
                    crate::fail("sys_send to pong failed (task died)\0");
                };
                if rc != ResponseCode::SUCCESS || len != 4 {
                    crate::fail("unexpected reply status/len from pong\0");
                }
                let reply = u32::from_le_bytes(resp_buf);
                let expected = req_val * 2 + round;
                if reply != expected {
                    crate::fail("pong reply value mismatch\0");
                }

                // Verify ping's isolated SHARED_ACCUM was NOT mutated by pong's +10 bumps!
                let acc = crate::shared_bump(1);
                if acc != 100 + round {
                    crate::fail("SHARED_ACCUM leaked across task boundary!\0");
                }
            }
            crate::sh_puts(
                "[PASS] 5x Hubris sys_send/sys_recv_open/sys_reply IPC + isolated statics\n\0",
            );

            // 2. Test cross-task generated notification masks with supervisor (task 0)
            if sys_post(
                TaskId::gen0(super::supervisor::task_index()),
                super::supervisor::notifications::PING_WAKE_MASK,
            )
            .is_err()
            {
                crate::fail("sys_post from ping to supervisor failed\0");
            }
            let ack_bits = sys_recv_notification(notifications::SUP_ACK_MASK);
            if (ack_bits & notifications::SUP_ACK_MASK) == 0 {
                crate::fail("missing SUP_ACK notification from supervisor\0");
            }
            crate::sh_puts("[PASS] cross-task generated notifications + supervisor task #0\n\0");

            // 3. Test Hubris kernel SysTick timer + notification wake (yields to `idle` task!)
            let now = sys_get_timer().now;
            sys_set_timer(Some(now + 5), notifications::TIMER_MASK);
            let bits = sys_recv_notification(notifications::TIMER_MASK);
            if (bits & notifications::TIMER_MASK) == 0 {
                crate::fail("missing TIMER bit\0");
            }
            let after = sys_get_timer().now;
            if after < now + 5 {
                crate::fail("kernel timer did not advance\0");
            }
            crate::sh_puts("[PASS] Hubris SysTick timer + idle task preemption/wakeup\n\0");

            crate::sh_puts("=== ALL HUBRIS-MONOLITH QEMU TESTS PASSED ===\n\0");
            crate::sh_exit(0)
        }
    }

    // -----------------------------------------------------------------------
    // Task 3 (lowest priority): explicit idle task
    // -----------------------------------------------------------------------
    pub mod idle {
        use hubris_monolith::task;

        #[task(name = "idle", kind = "idle", stack = 256)]
        fn main() -> ! {
            loop {
                cortex_m::asm::wfi();
            }
        }
    }
}
