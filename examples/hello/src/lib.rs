#![no_std]

use hubris_monolith::{KernelConfig, kernel_init};

#[kernel_init]
fn board_init() -> KernelConfig {
    // This function is called once in privileged mode before the kernel
    // starts. Configure clocks, peripherals, and early board setup here. Also,
    // tell the kernel how many SysTick ticks correspond to a kernel tick.

    KernelConfig {
        // Assuming we're on a 48MHz CPU, and want ticks every 1ms
        tick_divisor: 48_000,
    }
}

pub mod tasks {
    // Each task must be placed within its own module. The build system
    // automatically generates a `notifications` module and `task_index()`
    // helper next to the main function, which would otherwise collide.
    //
    // In a real project, these would probably be separate files.
    pub mod supervisor {
        use hubris_monolith::task;
        use userlib::sys_recv_notification;

        // Hubris requires a supervisor task. Define it as `kind="supervisor"`.
        #[task(
            name = "supervisor",
            kind = "supervisor",
            stack = 1024,
            // The kernel will post a notification to the supervisor on bit
            // zero whenever a task crashes. The supervisor needs to be able to
            // handle this, so the first notification must always be `FAULT`.
            //
            // See "What is the supervisor?" from the Hubris Reference:
            // https://hubris.oxide.computer/reference/#_what_is_the_supervisor
            notifications = [FAULT],
        )]
        fn main() -> ! {
            loop {
                // Wait for a task to fault...
                let _ = sys_recv_notification(notifications::FAULT_MASK);

                // Then handle it here
            }
        }
    }

    pub mod idle {
        use hubris_monolith::task;

        // Hubris also requires an idle task. Define it as `kind="idle"`.
        #[task(name = "idle", kind = "idle", stack = 256)]
        fn main() -> ! {
            loop {
                cortex_m::asm::wfi();
            }
        }
    }

    pub mod foo {
        use hubris_monolith::task;
        use userlib::{sys_post, sys_recv_notification, sys_send, TaskId};

        use crate::tasks;

        #[task(name = "foo", priority = 2, stack = 1024, start = true)]
        fn main() -> ! {
            // Your task code goes here!

            // For example, you might want to send an IPC to another task.
            let target = TaskId::gen0(tasks::bar::task_index());
            let mut resp = [0u8; 16];
            sys_send(target, 0, &[], &mut resp, &[]).ok();

            // Or post a notification.
            sys_post(target, tasks::bar::notifications::POKE_MASK).ok();

            // Or, when you have nothing else to do, park the task.
            loop {
                sys_recv_notification(0);
            }
        }
    }

    pub mod bar {
        use hubris_monolith::task;
        use userlib::{
            MessageOrNotification::{Message, Notification},
            ResponseCode, sys_recv_open, sys_reply,
        };

        #[task(
            name = "bar",
            priority = 1,
            stack = 1024,
            start = true,
            notifications = [POKE, UART_IRQ],
            // If a task needs access to memory-mapped peripherals (as defined
            // in your `chip.toml`), you can specify them like so:
            uses = ["uart0"],
            // And if you would like to route interrupts to a task (in the form
            // of notifications), you can define them like so:
            interrupts = { UART0_RX => UART_IRQ },
        )]
        fn main() -> ! {
            // Here's another example task. It responds to IPC calls with
            // "thanks!", and panics if notified with POKE.

            loop {
                let received = sys_recv_open(&mut [], notifications::POKE_MASK);

                match received {
                    Message(message) => {
                        sys_reply(message.sender, ResponseCode::SUCCESS, b"thanks!");
                    }
                    Notification(bits) => {
                        if (bits & notifications::POKE_MASK) != 0 {
                            panic!("i was poked!");
                        }
                    }
                }
            }
        }
    }
}
