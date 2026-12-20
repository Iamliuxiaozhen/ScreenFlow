//! Process tree lookup through `/proc`.

use screenflow_core::matcher::ProcTree;

pub struct ProcFs;

impl ProcTree for ProcFs {
    fn parent(&self, pid: i32) -> Option<i32> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        parse_ppid(&stat)
    }
}

/// `pid (comm) state ppid ...`. The command name may contain spaces and parentheses, so the
/// fields are taken after the *last* closing parenthesis.
pub fn parse_ppid(stat: &str) -> Option<i32> {
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_and_tricky_names() {
        assert_eq!(
            parse_ppid("24100 (chrome) S 23048 24099 24099 0 -1 4194560"),
            Some(23048)
        );
        assert_eq!(parse_ppid("5 (Web Content (x)) S 77 1 1 0"), Some(77));
        assert_eq!(parse_ppid("garbage"), None);
        assert_eq!(parse_ppid("1 (init) S"), None);
    }

    #[test]
    fn reads_own_parent() {
        let me = std::process::id() as i32;
        let parent = ProcFs.parent(me).expect("own /proc/<pid>/stat is readable");
        assert!(parent > 0);
        assert_eq!(ProcFs.parent(999_999_999), None);
    }
}
