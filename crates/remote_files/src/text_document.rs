//! Text decoding and save revision state, independent of the window.
use foundation::format;
use std::path::Path;
pub const MAX_TEXT_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteVersion {
    pub size: u64,
    pub digest: [u8; 32],
}
impl RemoteVersion {
    pub fn of(bytes: &[u8]) -> Self {
        use sha2::Digest as _;
        Self {
            size: bytes.len() as u64,
            digest: sha2::Sha256::digest(bytes).into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineEnding {
    Lf,
    CrLf,
    Cr,
}
impl LineEnding {
    fn text(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
            Self::Cr => "\r",
        }
    }
}

#[derive(Clone, Debug)]
pub struct TextFormat {
    pub bom: bool,
    endings: std::sync::Arc<Vec<LineEnding>>,
    preferred: LineEnding,
    baseline: std::sync::Arc<String>,
}
impl TextFormat {
    pub fn decode(source: &str) -> (String, Self) {
        let format = Self::from_source(source);
        ((*format.baseline).clone(), format)
    }

    pub fn prepare_save(&self, text: &str) -> (Vec<u8>, RemoteVersion, Self) {
        let contents = self.encode(text);
        let version = RemoteVersion::of(&contents);
        let format = Self::from_source(
            std::str::from_utf8(&contents).expect("encoded editor text is UTF-8"),
        );
        (contents, version, format)
    }

    fn from_source(source: &str) -> Self {
        let bom = source.starts_with('\u{feff}');
        let source = source.strip_prefix('\u{feff}').unwrap_or(source);
        let mut text = String::with_capacity(source.len());
        let mut endings = Vec::new();
        let mut chars = source.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '\r' => {
                    let ending = if chars.peek() == Some(&'\n') {
                        chars.next();
                        LineEnding::CrLf
                    } else {
                        LineEnding::Cr
                    };
                    endings.push(ending);
                    text.push('\n');
                }
                '\n' => {
                    endings.push(LineEnding::Lf);
                    text.push('\n');
                }
                _ => text.push(ch),
            }
        }
        let preferred = endings.first().copied().unwrap_or(LineEnding::Lf);
        Self {
            bom,
            endings: endings.into(),
            preferred,
            baseline: text.into(),
        }
    }
    pub fn encoding(&self) -> &'static str {
        if self.bom { "UTF-8 with BOM" } else { "UTF-8" }
    }
    pub fn line_endings(&self) -> &'static str {
        if self.endings.iter().any(|ending| *ending != self.preferred) {
            return "Mixed";
        }
        match self.preferred {
            LineEnding::Lf => "LF",
            LineEnding::CrLf => "CRLF",
            LineEnding::Cr => "CR",
        }
    }
    pub fn encode(&self, text: &str) -> Vec<u8> {
        let normalized;
        let text = if text.contains('\r') {
            normalized = text.replace("\r\n", "\n").replace('\r', "\n");
            normalized.as_str()
        } else {
            text
        };
        let lines: Vec<_> = text.split_inclusive('\n').collect();
        let mut endings = vec![self.preferred; lines.len()];
        if self.endings.iter().any(|ending| *ending != self.preferred) {
            let old: Vec<_> = self.baseline.split_inclusive('\n').collect();
            // Reconcile lines against the saved snapshot, rather than reusing indices
            // that shift whenever a line is inserted or deleted.
            let diff = similar::TextDiff::configure()
                .algorithm(similar::Algorithm::Patience)
                .diff_slices(&old, &lines);
            for op in diff.ops() {
                for (old_index, new_index) in op.old_range().zip(op.new_range()) {
                    if let Some(ending) = self.endings.get(old_index) {
                        endings[new_index] = *ending;
                    }
                }
            }
        }
        let mut bytes = Vec::with_capacity(text.len());
        if self.bom {
            bytes.extend_from_slice(&[0xef, 0xbb, 0xbf]);
        }
        for (index, line) in lines.into_iter().enumerate() {
            if let Some(line) = line.strip_suffix('\n') {
                bytes.extend_from_slice(line.as_bytes());
                bytes.extend_from_slice(endings[index].text().as_bytes());
            } else {
                bytes.extend_from_slice(line.as_bytes());
            }
        }
        bytes
    }
}

pub struct Loaded {
    pub text: String,
    pub format: TextFormat,
    pub version: RemoteVersion,
}

pub struct TextDocument {
    pub format: TextFormat,
    pub version: RemoteVersion,
    pub revisions: Revisions,
    pub saving: Option<Saving>,
    pub outcome: Option<Result<(), String>>,
}
impl TextDocument {
    pub fn new(format: TextFormat, version: RemoteVersion) -> Self {
        Self {
            format,
            version,
            revisions: Revisions::default(),
            saving: None,
            outcome: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SavePhase {
    Checking,
    Uploading,
}

/// 「改动到哪一版 / 写回到哪一版」的账本。
///
/// 分成两个数是因为**写回是异步的**:开写时抓的是某一版,路上用户还能接着改 ——
/// 回来后不能把「已写回」记到**最新**那一版上,否则那句「已写回」会盖住还没写回的改动
/// (见 [`Revisions::mark_saved`] 的调用处)。
#[derive(Default)]
pub struct Revisions {
    /// 编辑器每改一次 +1。
    pub current: u64,
    /// 最近一次**成功**写回远端的版本。
    pub saved: u64,
}

impl Revisions {
    /// 编辑器改动了一笔。
    pub fn edited(&mut self) {
        self.current += 1;
    }

    /// 记下「**这一版**已经写回远端」。⚠️ 传的必须是开写时那份快照的版本号,不是 `current`。
    pub fn mark_saved(&mut self, revision: u64) {
        self.saved = revision;
    }

    pub fn is_dirty(&self) -> bool {
        self.current != self.saved
    }
}

/// 一次在跑的写回。
pub struct Saving {
    pub format: TextFormat,
    pub version: RemoteVersion,
    pub phase: SavePhase,
    pub id: SaveOperationId,
    /// 抓那份文本时的版本号(见 [`Revisions`])。
    pub revision: u64,
    /// 已经写过去多少字节。
    pub done: u64,
    /// 这次要写多少字节(工具条上那行进度小字的分母)。
    pub total: u64,
}

impl Saving {
    pub fn matches(saving: Option<&Self>, operation_id: SaveOperationId) -> bool {
        saving.is_some_and(|saving| saving.id == operation_id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SaveOperationId(pub u64);

impl Default for SaveOperationId {
    fn default() -> Self {
        Self::new()
    }
}
impl SaveOperationId {
    pub fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(
            NEXT.try_update(
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
                |value| value.checked_add(1),
            )
            .expect("save operation identity exhausted"),
        )
    }
}

/// 读文本:先按大小把大的挡掉,再要求是 UTF-8。
pub fn read_text(path: &Path) -> Result<Loaded, String> {
    let metadata = std::fs::metadata(path).map_err(|error| format!("本地文件出错:{error}"))?;
    if metadata.len() > MAX_TEXT_BYTES {
        return Err(format!(
            "文件有 {},超过文本编辑的 {} 上限,就不在应用里打开了。",
            format::size(metadata.len()),
            format::size(MAX_TEXT_BYTES)
        ));
    }
    let bytes = std::fs::read(path).map_err(|error| format!("本地文件出错:{error}"))?;
    if bytes.contains(&0) {
        return Err("文件包含二进制内容，请使用系统程序打开。".into());
    }
    let version = RemoteVersion::of(&bytes);
    let source = String::from_utf8(bytes)
        .map_err(|_| "这不是 UTF-8 文本，请使用系统程序打开。".to_string())?;
    let (text, format) = TextFormat::decode(&source);
    Ok(Loaded {
        text,
        format,
        version,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decoding_and_encoding_round_trip_bom_unicode_and_line_endings() {
        for source in [
            "plain\ntext\n",
            "windows\r\ntext\r\n",
            "old\rtext\r",
            "mixed\r\nline\nlast\r",
            "\u{feff}中文\r\nnext\r\n",
            "no newline",
        ] {
            let (text, format) = TextFormat::decode(source);
            assert!(!text.contains('\r'));
            assert!(!text.starts_with('\u{feff}'));
            assert_eq!(format.encode(&text), source.as_bytes());
        }
    }
    #[test]
    fn new_lines_follow_the_document_style_without_doubled_carriage_returns() {
        let (_, format) = TextFormat::decode("first\r\n");
        assert_eq!(format.encode("first\nadded\n"), b"first\r\nadded\r\n");
        assert_eq!(format.encode("first\r\nadded\r\n"), b"first\r\nadded\r\n");
    }
    #[test]
    fn mixed_endings_follow_unchanged_lines_after_insertions_and_deletions() {
        let (_, format) = TextFormat::decode("first\r\nsecond\nthird\r");
        assert_eq!(format.encode("second\nthird\n"), b"second\nthird\r");
        assert_eq!(
            format.encode("first\ninserted\nsecond\nthird\n"),
            b"first\r\ninserted\r\nsecond\nthird\r"
        );
        assert_eq!(
            format.encode("first\nchanged\nthird\n"),
            b"first\r\nchanged\nthird\r"
        );
    }
    #[test]
    fn subsequent_saves_use_the_saved_snapshot_for_mixed_endings() {
        let (_, format) = TextFormat::decode("\u{feff}first\r\nsecond\nthird\r");
        let saved = format.encode("inserted\nfirst\nsecond\nthird\n");
        let (_, saved_format) = TextFormat::decode(std::str::from_utf8(&saved).unwrap());
        // A later edit (including one made while the previous upload ran) must
        // reconcile against the uploaded snapshot, not the original line indices.
        assert_eq!(
            saved_format.encode("inserted\nsecond\nthird\n"),
            "\u{feff}inserted\r\nsecond\nthird\r".as_bytes()
        );
    }
    #[test]
    fn same_size_content_changes_have_different_remote_versions() {
        assert_ne!(RemoteVersion::of(b"before"), RemoteVersion::of(b"after!"));
        assert_eq!(RemoteVersion::of(b"same"), RemoteVersion::of(b"same"));
    }
    #[test]
    fn saving_a_snapshot_never_marks_newer_edits_as_saved() {
        let mut revisions = Revisions::default();
        revisions.edited();
        let snapshot = revisions.current;
        revisions.edited();
        revisions.mark_saved(snapshot);
        assert!(revisions.is_dirty());
    }
}
