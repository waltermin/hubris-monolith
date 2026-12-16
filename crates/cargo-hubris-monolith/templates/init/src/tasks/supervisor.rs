use hubris_monolith::task;

#[task(
    name = "supervisor",
    kind = "supervisor",
    stack = 1024,
    notifications = [FAULT],
)]
fn main() -> ! {
    todo!("write your supervisor here");
}
