use crate::rng::Rng;

pub const SEARCH_WORD: &str = "pagination";
pub const SEARCH_SHARE: f64 = 0.05;
const PROMPT_LINE_MAX_CHARS: usize = 200;

const LATIN: &[&str] = &[
    "fix",
    "the",
    "login",
    "page",
    "add",
    "tests",
    "for",
    "parser",
    "refactor",
    "query",
    "thread",
    "why",
    "does",
    "build",
    "fail",
    "on",
    "linux",
    "update",
    "docs",
    "make",
    "button",
    "dark",
    "mode",
    "check",
    "index",
    "size",
    "rename",
    "module",
    "move",
    "settings",
    "into",
    "toml",
    "review",
    "this",
    "diff",
    "explain",
    "error",
    "cache",
    "price",
    "table",
    "chart",
    "bucket",
    "drawer",
    "export",
    "csv",
    "please",
    "again",
    "still",
    "broken",
    "after",
    "merge",
    "branch",
    "commit",
    "and",
    "then",
    "run",
    "clippy",
    "migration",
    "schema",
    "slow",
    "screen",
    "layout",
    "spacing",
    "font",
    "icon",
    "tray",
    "menu",
    "window",
    "scroll",
    "filter",
    "search",
    "sort",
    "column",
    "header",
    "footer",
    "api",
    "token",
    "session",
    "turn",
    "project",
    "copy",
    "paste",
    "look",
    "at",
    "file",
    "line",
    "crash",
    "panic",
    "unwrap",
    "result",
    "option",
    "trait",
];

const VIETNAMESE: &[&str] = &[
    "sửa", "lỗi", "trang", "đăng", "nhập", "kiểm", "tra", "giao", "diện", "dữ", "liệu", "thêm",
    "nút", "màu", "nền", "tối", "chạy", "thử", "tại", "sao", "không", "được", "cập", "nhật", "tài",
    "liệu", "giúp", "mình", "xem", "lại", "đoạn", "này", "bị", "chậm", "quá", "làm", "tiếp",
    "phần", "còn", "thiếu", "đúng", "chưa", "ảnh", "chụp", "màn", "hình", "bảng", "số", "đo",
    "hiển", "thị", "ở", "cột", "dòng", "nhanh", "hơn", "đổi", "tên", "tệp", "thư", "mục",
];

const CJK: &[&str] = &[
    "修复",
    "登录",
    "页面",
    "错误",
    "测试",
    "添加",
    "设置",
    "检查",
    "数据",
    "导出",
    "ログイン",
    "画面",
    "エラー",
    "確認",
    "設定",
    "表示",
    "버그",
    "수정",
    "화면",
    "확인",
];

const PROJECT_FIRST: &[&str] = &[
    "atlas", "kite", "ember", "harbor", "quill", "maple", "orbit", "cobalt", "lumen", "pebble",
    "tundra", "willow", "saffron", "cinder", "juniper", "nimbus",
];

const PROJECT_SECOND: &[&str] = &[
    "web", "api", "core", "app", "cli", "docs", "shop", "admin", "sync", "lab", "kit", "site",
];

#[must_use]
pub fn project_names(rng: &mut Rng, count: usize) -> Vec<String> {
    let mut names = Vec::with_capacity(count);
    while names.len() < count {
        let name = format!("{}-{}", rng.pick(PROJECT_FIRST), rng.pick(PROJECT_SECOND));
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

#[must_use]
pub fn prompt_line(rng: &mut Rng) -> String {
    let style = rng.weighted(&[0.6, 0.28, 0.12]);
    let word_count = rng.log_normal(12.0, 0.7).clamp(2.0, 60.0) as usize;
    let search_at = rng
        .chance(SEARCH_SHARE)
        .then(|| rng.below(word_count.min(8)));
    let mut line = String::new();
    let mut chars = 0usize;
    for position in 0..word_count {
        let word = if search_at == Some(position) {
            SEARCH_WORD
        } else {
            pick_word(rng, style)
        };
        let added = word.chars().count() + usize::from(!line.is_empty());
        if chars + added > PROMPT_LINE_MAX_CHARS {
            break;
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
        chars += added;
    }
    line
}

fn pick_word(rng: &mut Rng, style: usize) -> &'static str {
    match style {
        1 if rng.chance(0.7) => rng.pick(VIETNAMESE),
        2 if rng.chance(0.6) => rng.pick(CJK),
        _ => rng.pick(LATIN),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_lines_stay_within_the_cap_and_carry_the_search_word_at_its_share() {
        let mut rng = Rng::new(7);
        let lines: Vec<String> = (0..4_000).map(|_| prompt_line(&mut rng)).collect();
        assert!(
            lines
                .iter()
                .all(|l| l.chars().count() <= PROMPT_LINE_MAX_CHARS)
        );
        assert!(lines.iter().all(|l| !l.is_empty()));
        let hits = lines.iter().filter(|l| l.contains(SEARCH_WORD)).count();
        assert!((150..=250).contains(&hits), "{hits} of 4000 lines");
        assert!(lines.iter().any(|l| !l.is_ascii()));
    }

    #[test]
    fn project_names_are_unique() {
        let names = project_names(&mut Rng::new(1), 62);
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len());
    }
}
