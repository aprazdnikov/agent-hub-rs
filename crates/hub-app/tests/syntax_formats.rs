use syntect::dumps::{dump_to_writer, from_reader, from_uncompressed_data};
use syntect::easy::HighlightLines;
use syntect::highlighting::ThemeSet;
use syntect::parsing::{SyntaxDefinition, SyntaxSet};

#[test]
fn original_syntax_and_theme_dumps_still_highlight_rust() -> anyhow::Result<()> {
    let themes = ThemeSet::load_defaults();
    let theme = themes.themes.get("base16-ocean.dark").ok_or_else(|| anyhow::anyhow!("theme"))?;
    for set in [SyntaxSet::load_defaults_newlines(), SyntaxSet::load_defaults_nonewlines()] {
        let rust = set.find_syntax_by_extension("rs").ok_or_else(|| anyhow::anyhow!("Rust"))?;
        let mut lines = HighlightLines::new(rust, theme);
        let tokens = lines.highlight_line("fn main() {}\n", &set)?;
        assert!(tokens.windows(2).any(|pair| matches!(pair, [left, right] if left.0 != right.0)));
    }
    Ok(())
}

#[test]
fn legacy_fixed_width_and_yaml() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let bytes = [2, 0, 0, 0, 0, 0, 0, 0, 65, 66];
    assert_eq!(from_uncompressed_data::<String>(&bytes)?, "AB");
    assert!(from_uncompressed_data::<String>(&bytes[..9]).is_err());
    let mut compressed = Vec::new();
    dump_to_writer(&"AB", &mut compressed)?;
    assert_eq!(from_reader::<String, _>(compressed.as_slice())?, "AB");
    let yaml = "name: Old\nscope: source.old\ncontexts:\n  main:\n    - match: 'foo'\n      scope: keyword.old\n";
    assert_eq!(SyntaxDefinition::load_from_str(yaml, true, None)?.name, "Old");
    assert!(SyntaxDefinition::load_from_str("name: [", true, None).is_err());
    Ok(())
}
