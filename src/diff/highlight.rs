use super::model::File;
use crate::theme::Palette;
use eframe::egui::Color32;
use std::{ops::Range, path::Path, sync::LazyLock};
use syntect::easy::ScopeRangeIterator;
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxSet};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Token {
    Comment,
    Keyword,
    Literal,
    String,
    Name,
    Type,
}

impl Token {
    pub fn color(self, pal: &Palette) -> Color32 {
        match self {
            Self::Comment => pal.syntax_comment,
            Self::Keyword => pal.ref_remote,
            Self::Literal => pal.accent_blue,
            Self::String => pal.syntax_string,
            Self::Name => pal.syntax_name,
            Self::Type => pal.accent_green,
        }
    }
}

pub type Highlight = Vec<Vec<(Range<usize>, Token)>>;
static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
static RULES: LazyLock<Vec<(Scope, Token)>> = LazyLock::new(|| {
    use Token::*;
    [("comment", Comment), ("string", String), ("constant", Literal), ("keyword", Keyword),
     ("storage", Keyword), ("entity.name.function", Name), ("support.function", Name),
     ("entity.name", Type), ("support.type", Type), ("markup.heading", Name)]
        .map(|(prefix, token)| (Scope::new(prefix).unwrap(), token)).into()
});

// 缓存的是语义类别而不是颜色，切换主题时不需要重新解析多行语法。
pub fn parse(path: &str, file: &File, cancelled: impl Fn() -> bool) -> Option<Highlight> {
    if !file.rich || file.len() == 0 || cancelled() { return None; }
    let path = Path::new(path);
    let ext = path.extension().or_else(|| path.file_name())?.to_str()?;
    let syntax = SYNTAXES.find_syntax_by_extension(ext)?;
    let mut state = ParseState::new(syntax);
    let mut stack = ScopeStack::new();
    let mut result = Vec::with_capacity(file.len());
    for i in 0..file.len() {
        if cancelled() { return None; }
        let line = file.raw(i);
        let ops = state.parse_line(line, &SYNTAXES).ok()?;
        let mut spans = Vec::new();
        for (range, op) in ScopeRangeIterator::new(&ops, line) {
            stack.apply(op).ok()?;
            if range.is_empty() { continue; }
            let token = stack.as_slice().iter().rev().find_map(|&scope| {
                RULES.iter().find_map(|(prefix, token)| prefix.is_prefix_of(scope).then_some(*token))
            });
            if let Some(token) = token { spans.push((range, token)); }
        }
        result.push(spans);
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::model::sample;

    #[test]
    fn comments_keep_state_across_lines() {
        let doc = sample("", "/*\n这是注释\n*/\nfn main() {}", false);
        let spans = parse("a.rs", &doc.files[1], || false).unwrap();
        assert_eq!(spans[1][0].1, Token::Comment);
        assert!(spans[3].iter().any(|s| s.1 == Token::Keyword));
        assert!(parse("plain.unknownext", &doc.files[1], || false).is_none());
    }
}
