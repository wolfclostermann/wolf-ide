use super::*;

/// The lines as text, without the padding at their ends.
fn text(source: &str, width: usize) -> Vec<String> {
    render(source, width)
        .iter()
        .map(|l| l.to_string().trim_end().to_string())
        .collect()
}

/// Every line fits in `width` cells, at every width from `from` up.
fn fits(source: &str, from: usize) {
    for width in from..=90 {
        for line in render(source, width) {
            assert!(line.width() <= width, "{width}: {line:?}");
        }
    }
}

/// The style of the first span containing `part`.
fn style_of(source: &str, part: &str) -> Style {
    let lines = render(source, 80);
    let mut spans = lines.iter().flat_map(|l| &l.spans);
    let span = spans.find(|s| s.content.contains(part));
    span.unwrap_or_else(|| panic!("no {part:?} in {lines:?}"))
        .style
}

#[test]
fn headings_and_paragraphs_wrap_and_are_set_apart() {
    let source = "# Title\n## Part\n### Small\nOne two three\nfour five.\n\n\n\nNext.  \nBroken.";
    assert_eq!(
        text(source, 80),
        [
            "Title",
            "",
            "Part",
            "",
            "Small",
            "",
            "One two three four five.",
            "",
            "Next.",
            "Broken."
        ]
    );
    assert_eq!(
        text("One two three\nfour five.", 9),
        ["One two", "three", "four", "five."]
    );
    assert!(
        style_of(source, "Title")
            .add_modifier
            .contains(Modifier::UNDERLINED)
    );
    assert_eq!(style_of(source, "Part").fg, Some(Color::Cyan));
    assert!(
        style_of(source, "Small")
            .add_modifier
            .contains(Modifier::BOLD)
    );
    assert_eq!(text("abcdefghij", 4), ["abcd", "efgh", "ij"]);
    assert!(text("", 10).is_empty());
    fits(source, 1);
}

#[test]
fn inline_styles() {
    let source = "plain **bold** *italic* `code` ~~gone~~ **_both_**.";
    assert_eq!(text(source, 80), ["plain bold italic code gone both."]);
    assert_eq!(
        text(source, 12),
        ["plain bold", "italic code", "gone both."]
    );
    let has = |part, m| style_of(source, part).add_modifier.contains(m);
    assert!(has("bold", Modifier::BOLD) && !has("plain", Modifier::BOLD));
    assert!(has("italic", Modifier::ITALIC));
    assert!(has("gone", Modifier::CROSSED_OUT));
    assert!(has("both", Modifier::BOLD | Modifier::ITALIC));
    assert_eq!(style_of(source, "code").fg, Some(Color::Yellow));
}

#[test]
fn lists_nest_and_number() {
    let source = "- one\n- two words that wrap\n  - inner\n    1. deep\n-\n\n3. third\n4. fourth\n";
    assert_eq!(
        text(source, 80),
        [
            "• one",
            "• two words that wrap",
            "  • inner",
            "    1. deep",
            "•",
            "",
            "3. third",
            "4. fourth"
        ]
    );
    assert_eq!(
        text("- two words that wrap\n  - inner text here", 14),
        ["• two words", "  that wrap", "  • inner text", "    here"]
    );
    // Deeper than fits: the innermost markers stay.
    let deep = "- a\n  - b\n    - c\n      - d\n        - e\n";
    assert!(text(deep, 8).iter().any(|l| l.ends_with("• e")));
    fits(source, 4);
    fits(deep, 4);
}

#[test]
fn task_lists_have_boxes() {
    let source = "- [ ] open item\n- [x] done item\n\n1. [X] numbered\n";
    assert_eq!(
        text(source, 80),
        ["[ ] open item", "[x] done item", "", "1. [x] numbered"]
    );
    assert_eq!(text("- [ ] open item", 10), ["[ ] open", "    item"]);
}

#[test]
fn quotes_have_bars() {
    let source = "> quoted words here\n>\n> > inner\n\nafter";
    assert_eq!(
        text(source, 80),
        ["│ quoted words here", "│", "│ │ inner", "", "after"]
    );
    assert_eq!(
        text("> quoted words here", 10),
        ["│ quoted", "│ words", "│ here"]
    );
    fits(source, 4);
    fits(&format!("{}x", "> ".repeat(2000)), 2);
}

#[test]
fn fenced_code_keeps_its_spacing_and_cuts_only_what_does_not_fit() {
    let source = "```rust\nfn main() {\n\tlet  x = 1;\n\n**not bold**\n}\n```";
    assert_eq!(
        text(source, 80),
        [
            "  fn main() {",
            "      let  x = 1;",
            "",
            "  **not bold**",
            "  }"
        ]
    );
    assert_eq!(
        text("```\ncargo build --release\nabcdefghijklmnop\n```", 16),
        [
            "  cargo build",
            "  ↪ --release",
            "  abcdefghijklmn",
            "  ↪ op"
        ]
    );
    fits(source, 1);
    // Indented code, and a fence inside a list.
    assert_eq!(text("    indented", 20), ["  indented"]);
    assert_eq!(
        text("- item\n\n  ```\n  x\n  ```", 20),
        ["• item", "", "    x"]
    );
}

#[test]
fn tables_fit_or_become_records() {
    let source = "| Key | Action | N |\n|---|---|--:|\n| `v` | read the file of the task | 1 |\n| q | quit | 22 |";
    assert_eq!(
        text(source, 80),
        [
            "Key │ Action                    │  N",
            "────┼───────────────────────────┼───",
            "v   │ read the file of the task │  1",
            "q   │ quit                      │ 22",
        ]
    );
    assert_eq!(
        text(source, 24),
        [
            "Key │ Action        │  N",
            "────┼───────────────┼───",
            "v   │ read the file │  1",
            "    │ of the task   │",
            "q   │ quit          │ 22",
        ]
    );
    assert_eq!(
        text(source, 14),
        [
            "Key: v",
            "Action: read",
            "the file of",
            "the task",
            "N: 1",
            "",
            "Key: q",
            "Action: quit",
            "N: 22",
        ]
    );
    assert_eq!(
        text("| aaaaaaaaaa | b |\n|--|--|", 6),
        ["aaaaaa", "aaaa:", "b:"]
    );
    fits(source, 2);
}

#[test]
fn rules_links_images_and_html() {
    assert_eq!(text("a\n\n---\n\nb", 6), ["a", "", "──────", "", "b"]);
    let source = "See [the spec](docs/SPEC.md), <https://example.com> and ![a cat](cat.png).";
    assert_eq!(
        text(source, 80),
        ["See the spec (docs/SPEC.md), https://example.com and [image: a cat] (cat.png)."]
    );
    fits(source, 3);
    assert_eq!(
        text("<!-- note -->\n\nx <b>y</b>", 40),
        ["<!-- note -->", "", "x <b>y</b>"]
    );
}

#[test]
fn front_matter_is_dimmed_and_no_heading() {
    let source = "\u{feff}---\r\nid: abc\r\nrepos:\r\n  - wi\r\n---\r\n# Title\r\n";
    assert_eq!(
        text(source, 40),
        ["---", "id: abc", "repos:", "  - wi", "---", "", "Title"]
    );
    assert_eq!(style_of(source, "id: abc"), dim());
    // Never closed: just Markdown.
    assert_eq!(text("---\nid: abc", 8)[0], "────────");
}

#[test]
fn a_body_is_drawn_without_its_first_title() {
    let lines: Vec<String> = render_body("intro\n\n# Export\n\n## Notes\n# Second\n", 40)
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(lines, ["intro", "", "Notes", "", "Second"]);
}

/// Nothing of a file may drive the terminal, however it is written.
#[test]
fn control_characters_and_escape_sequences_are_dropped() {
    let bad = "a\x1b[31mred\x07\x08\r\u{9b}2J\x7f \u{202e}x";
    let source = format!(
        "---\n{bad}\n---\n# {bad}\n\n{bad} &#27;[2J `{bad}` [l](x&#27;]0;t)\n\n- {bad}\n\n> {bad}\n\n```\n{bad}\n```\n\n| {bad} |\n|--|\n| {bad} |\n\n<div>{bad}</div>\n"
    );
    for width in [4, 80] {
        let lines = render(&source, width);
        for span in lines.iter().flat_map(|l| &l.spans) {
            let hostile = |c: char| c.is_control() || c == '\u{202e}';
            assert!(!span.content.contains(hostile), "{span:?}");
        }
    }
    assert!(text(&source, 80).iter().any(|l| l.contains("a[31mred2J x")));
}

#[test]
fn wide_characters_and_combining_marks_are_measured() {
    // Each of these takes two cells.
    assert_eq!(text("漢字漢字漢", 4), ["漢字", "漢字", "漢"]);
    assert_eq!(text("ab 漢字", 5), ["ab 漢", "字"]);
    // e with a combining acute takes one.
    let accented = "e\u{301}".repeat(6);
    assert_eq!(
        text(&accented, 3),
        ["e\u{301}".repeat(3), "e\u{301}".repeat(3)]
    );
    let source =
        "漢字 👩‍👩‍👧 e\u{301}\n\n```\n漢字漢字漢字\n```\n\n| 漢字漢字 | b |\n|--|--|\n| 漢 | 字字字 |";
    fits(source, 4);
}
