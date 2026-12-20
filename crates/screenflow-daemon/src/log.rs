//! Minimal logger. systemd's journal understands the `<N>` priority prefixes.

fn emit(prio: u8, msg: &str) {
    eprintln!("<{prio}>{msg}");
}

pub fn warn(msg: &str) {
    emit(4, msg);
}
pub fn info(msg: &str) {
    emit(6, msg);
}
