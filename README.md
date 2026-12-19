# hubris-monolith

An ergonomic build system for Oxide's [Hubris](https://github.com/oxidecomputer/hubris).

## Background

Hubris is an embedded operating system created by Oxide Computer. It's quite an interesting design (you can [read all about it here](https://hubris.oxide.computer/reference/)), and well suited for systems where fault isolation, reliability, and reasonability are important. However, Hubris isn't currently packaged for outside use, so the upstream repo contains all of Oxide's own application-specific configs, tasks, and libraries. This makes it somewhat cumbersome to use for other projects.

There is prior art for making an independent build system, specifically [exhubris](https://github.com/cbiffle/exhubris). It's made by the creator of Hubris (Cliff Biffle!) and uses separately-compiled tasks with KDL configuration files. You should check it out! It might be a good fit for you. However, I had some frustrations when using it on a larger project, specifically around code size and managing said config files. So this is my humble attempt to build upon it :)

What makes hubris-monolith different:
- There's minimal build system scaffolding. At the top level, there's just a single Rust crate with a couple of config files. It should feel very familiar if you've used `embassy` or `cortex-m-rt`.
- Tasks are defined and configured directly in the codebase with a `#[task(...)]` macro, rather than external configuration files.
- All tasks are compiled together, saving lots of flash for more complicated projects.
- Despite this, you still get all the benefits of Hubris. This means memory protection, fault isolation, preemptive scheduling, and synchronous IPCs.

Sound good? Let's get started!

## Getting started

First, install the CLI tool:

```sh
cargo install cargo-hubris-monolith
```

Then, use `cargo hubris-monolith new` to scaffold a new project in your directory of choice. Finally, `cargo hubris-monolith build` to compile it into a binary. Congratulations! You now have a minimal project that doesn't do much, and won't work on your hardware (yet). Let's fix that.

## Configuring your project

### `rust-toolchain.toml` and `.cargo/config.toml`

Both of these files specify the target architecture for the project. To configure them for your microcontroller, please reference the handy table[^1] below:

| CPU | Target (without FPU) | Target (with FPU) |
| - | - | - |
| `cortex-m0`, `cortex-m0plus`, `cortex-m1` | `thumbv6m-none-eabi`| N/A |
| `cortex-m3` | `thumbv7m-none-eabi` | N/A |
| `cortex-m4`, `cortex-m7` | `thumbv7em-none-eabi` | `thumbv7em-none-eabihf` |
| ~~`cortex-m23`~~ | ~~`thumbv8m.base-none-eabi`~~ | N/A |
| `cortex-m33`, `cortex-m35p`, `cortex-m52`, `cortex-m55`, `cortex-m85` | `thumbv8m.main-none-eabi` | `thumbv8m.main-none-eabihf` |

The upstream Hubris kernel does not currently support building for the `cortex-m23`.

[^1]: Based on [this document](https://developer.arm.com/-/media/Arm%20Developer%20Community/PDF/Cortex-A%20R%20M%20datasheets/Arm%20Cortex-M%20Comparison%20Table_v3.pdf) from ARM.

### `chip.toml`

Every microcontroller has a unique set of peripherals, IRQs, and memory mappings; this is the place to define them. Nearly all of this information can be found in the datasheet. Ensure that the `target` and `cpu` fields match your project and microcontroller.

Note that peripheral regions need to satisfy the chip's MPU alignment rules. On ARMv8-M, this means align to 32 bytes. On ARMv6-M and ARMv7-M, the region size must be a power of two, and the base must be naturally aligned (i.e. a multiple of its own size).

### `Hubris.toml`

This one is fairly simple. It tells hubris-monolith where to pull the kernel from, where to find the `chip.toml`, and how much stack memory to allocate to the kernel. The defaults that `new` writes are usually fine, though you'd want to change them if you're using a different kernel version (possibly your own?).

## A complete example

At this point, you should have something that can successfully boot on your chip. Great! But if you want to make something useful, there's still some more to learn. 

If you prefer to look at code rather than docs, there's a fully annotated example project in [`examples/hello`](https://github.com/waltermin/hubris-monolith/tree/main/examples/hello). If that's not enough, or you just like reading, then continue on.

## Initialization

Every hubris-monolith project requires an initialization function, tagged with the `#[kernel_init]` macro, which will be called on startup before the kernel is run. This is a good place to configure peripherals and clocks on your chip. This function must return a `KernelConfig`, which (presently) just describes how many CPU cycles correspond to each kernel tick.

Any static variables read from or written to inside the initialization function will be deallocated and inaccessible once the initialization function exits, and the kernel starts. This does not apply to statics located at fixed addresses, such as chip configuration registers. See [Megabin and you](#megabin-and-you) for more details.

## Defining tasks

In hubris-monolith, defining a task is as simple as creating a module, writing a main function for it, and tagging it with the `#[task(...)]` macro. Inside the macro, various task properties can be configured. A complete, commented example is shown below:

```rust
#[task(
    // The name of this task. Required.
    name = "example",
    // What kind of task this is. Optional, defaults to "task". Set to
    // "supervisor" or "idle" to define your supervisor and idle tasks
    // respectively.
    kind = "task",
    // What priority level this task should run at. A higher number means a
    // lower execution priority. Required for kind="task".
    priority = 1,
    // How many bytes of stack should be allocated to this task. Required.
    stack = 1024,
    // Whether this task should be automatically started at startup. Required.
    start = true,
    // Which peripheral regions (defined in your `chip.toml`) this task uses.
    uses = ["uart0"],
    // The set of named notifications that can be posted to this task.
    notifications = [WAKE, UART_IRQ],
    // Which chip interrupts (defined in your `chip.toml`) to route to this
    // task, and which notification to assign each one.
    // 
    // Each interrupt can only be routed to at most one task, but the
    // notification bit can be reused across multiple interrupts.
    interrupts = { UART0_RX => UART_IRQ },
)]
fn main() -> ! { /* your task code here */ }
```

Because hubris-monolith will automatically generate helpers next to a task's main function, each task must be placed in its own Rust module to prevent collisions.

### Required tasks

Hubris requires two tasks in particular to always exist: a supervisor task, and an idle task.

The [supervisor](https://hubris.oxide.computer/reference/#supervisor) is a special task responsible for handling task crashes. It can be defined by setting `kind="supervisor"` in a task definition. Note that the first notification of the supervisor must always be defined as `FAULT`, since the kernel needs to be able to notify it when a task dies.

The idle task is a special task that runs at lowest priority, and is scheduled to execute when nothing else needs to. It can be defined by setting `kind="idle"` in a task definition. A typical implementation of the idle task simply does nothing in a power-efficient manner, usually by running the `WFI` instruction in a loop.

## Getting ahold of another task

To facilitate IPC between tasks, hubris-monolith will automatically generate a sibling function next to each task's main, called `fn task_index() -> u16`. Because task ordering is resolved at link time, this must be a helper function instead of a compile-time constant.

Note that a task index is *not* a complete task ID, as it does not contain a generation number. See [Death and IPC](https://hubris.oxide.computer/reference/#death) from the Hubris Reference for more information.

### Notifications

In addition to the `task_index` function, hubris-monolith also generates a sibling `notifications` module next to each task, describing the layout of the notifications bitfield for the task. It holds consts named `<NAME>_BIT` and `<NAME>_MASK` for every named notification defined in `notifications = [ ... ]`.

When allocating notification bits, the topmost bit is always reserved for use by a timer multiplexer or runtime environment. This means that a task can have at most 31 named notifications. This rule was inherited from Oxide's build system, which does the same for their own high-level userlib.

## What next?

Make something cool! Let me know at `me@waltermin.com`! Tell your friends too! I think that Hubris is a wonderful little RTOS, and I wish for it to be more accessible and easier to use. To that end, I've been building an unofficial Hubris ecosystem, of which hubris-monolith is just one part.

Other related things I've made:
- [hubris-userlib](https://github.com/waltermin/hubris-userlib) - a standalone syscall library for Hubris. It's the default for projects created with `cargo hubris-monolith new`, so you're probably already using it!
- [hubris-async](https://github.com/waltermin/hubris-async) - an async executor for Hubris! Allows futures to await timers, notifications, and recv, though sending an IPC is (by design) still synchronous.
- Coming soon: a syscall library in C, a debugger??

## Some caveats

- This is a new system that hasn't been thoroughly battle tested yet. If you run into any issues, please [let me know](https://github.com/waltermin/hubris-monolith/issues).
- Since everything compiles as a single crate and cannot be parallelized, build times may be slower. This can be mitigated by making a [workspace](https://doc.rust-lang.org/cargo/reference/workspaces.html) and splitting task implementations or shared libraries into their own packages.
- There isn't a concept of an "app" like exhubris has, which allows you to configure different firmware builds that reuse some set of tasks. Again, workspaces can help here.
- The debugging experience hasn't been refined. This is on my shortlist, I just haven't had the time yet.
  - Oxide's [Humility](https://github.com/oxidecomputer/humility) debugger is very specialized to their particular application, and won't work with general hubris-monolith projects.

## Megabin and you

By default, hubris-monolith compiles every userspace task together as a single unit. While this has many benefits, like significantly reducing binary sizes and improving code optimization, it does lead to some complexity. Without any changes, the compiler will choose a single location in memory for each static variable, and emit code that references that address. This is a problem, since each task in Hubris gets its own isolated memory and can't safely reference a shared region.

The solution is implemented by a component called [megabin](https://github.com/waltermin/megabin). It takes a program with several entrypoints (one for each task, and one for the `#[kernel_init]`), analyzes each one to figure out what static variables it can reach, and then moves each variable into an isolated region on the stack. This means that even if task A and task B both reference a static variable with the same name, each one will get a unique, isolated copy.

This process is fully automatic, and most developers won't notice any changes. However, there may still be edge cases that haven't been found yet. If you encounter any bugs with codegen or soundness, please [open an issue](https://github.com/waltermin/megabin/issues) on the megabin repo.

## License

Licensed under either of

 * Apache License, Version 2.0
   ([LICENSE-APACHE](https://github.com/waltermin/hubris-monolith/blob/main/LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
 * MIT license
   ([LICENSE-MIT](https://github.com/waltermin/hubris-monolith/blob/main/LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.

## Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
