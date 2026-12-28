//! An optional, bounded, read-only probe independent of Linux metric collection.
use crate::HostSystem;
pub const PROBE: &str = r#"LC_ALL=C
export LC_ALL
printf 'kernel=%s\n' "$(uname -s)"
for release in /etc/os-release /usr/lib/os-release; do
  if test -r "$release"; then
    while IFS='=' read -r key value || test -n "$key"; do
      case "$key" in ID|ID_LIKE) printf '%s=%s\n' "$key" "$value";; esac
    done < "$release"
    break
  fi
done"#;

pub fn parse(text: &str) -> Option<HostSystem> {
    let mut id = "";
    let mut like = "";
    let mut kernel = "";
    for (key, value) in text.lines().filter_map(|l| l.split_once('=')) {
        let value = value.trim_matches(['\'', '"']);
        match key {
            "ID" => id = value,
            "ID_LIKE" => like = value,
            "kernel" => kernel = value,
            _ => {}
        }
    }
    if !kernel.eq_ignore_ascii_case("linux") {
        return None;
    }
    Some(HostSystem::remote(id, like, kernel))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identity_without_metrics() {
        assert_eq!(parse("kernel=Linux\nID=ubuntu"), Some(HostSystem::Ubuntu));
        assert_eq!(
            parse("kernel=Linux\nID_LIKE=\"debian ubuntu\""),
            Some(HostSystem::Debian)
        );
        assert_eq!(parse("kernel=Linux"), Some(HostSystem::Linux));
        assert_eq!(parse("exec denied"), None);
    }
}
