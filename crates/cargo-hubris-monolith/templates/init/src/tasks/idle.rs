use hubris_monolith::task;

#[task(name = "idle", kind = "idle", stack = 256)]
fn main() -> ! {
    loop {
        cortex_m::asm::wfi();
    }
}
