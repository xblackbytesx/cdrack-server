//! The design system's rules, checked on the files (decision 18 and 31):
//! semantic classes only and all of them defined, nothing the CSP would
//! block, the light theme complete and identical in both places, htmx as
//! vetted.

use std::collections::BTreeSet;
use std::path::Path;

fn read(rel: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)).unwrap()
}

fn templates() -> Vec<(String, String)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let mut v: Vec<(String, String)> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "html"))
        .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read_to_string(&p).unwrap()))
        .collect();
    v.sort();
    v
}

/// Class names written literally in templates (template expressions inside
/// a class attribute are skipped).
fn template_classes() -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (_, t) in templates() {
        for part in t.split("class=\"").skip(1) {
            let value = part.split('"').next().unwrap_or("");
            for c in value.split_whitespace() {
                if !c.contains('{') && !c.contains('}') && !c.contains('%') {
                    out.insert(c.to_string());
                }
            }
        }
    }
    out
}

#[test]
fn every_class_in_the_templates_is_defined() {
    let css = read("static/app.css");
    let missing: Vec<String> = template_classes().into_iter().filter(|c| !css.contains(&format!(".{c}"))).collect();
    assert!(missing.is_empty(), "classes used but not styled (or a typo): {missing:?}");
}

#[test]
fn no_utility_classes() {
    // Utility-style names (spacing, color, layout shorthands) are not part
    // of this design system.
    let suspicious = |c: &str| {
        let utility_prefixes =
            ["mt-", "mb-", "ml-", "mr-", "p-", "px-", "py-", "m-", "text-", "bg-", "flex-", "w-", "h-", "col-"];
        utility_prefixes.iter().any(|p| c.starts_with(p)) || ["flex", "grid", "hidden", "block", "row"].contains(&c)
    };
    let found: Vec<String> = template_classes().into_iter().filter(|c| suspicious(c)).collect();
    assert!(found.is_empty(), "utility classes: {found:?}");
}

#[test]
fn nothing_the_csp_would_block() {
    for (name, t) in templates() {
        assert!(!t.contains(" style=\""), "{name}: inline style attribute");
        assert!(!t.contains("<style"), "{name}: style element");
        for part in t.split("<script").skip(1) {
            let tag = part.split('>').next().unwrap_or("");
            assert!(tag.contains("src=\""), "{name}: inline script");
        }
        assert!(!t.contains(" on") || !t.contains("=\"javascript"), "{name}: javascript URL");
        for attr in ["onclick=", "onload=", "onsubmit=", "onchange=", "oninput="] {
            assert!(!t.contains(attr), "{name}: inline handler {attr}");
        }
        assert!(!t.contains("hx-on"), "{name}: hx-on needs eval");
        assert!(!t.contains("http://") && !t.contains("https://"), "{name}: external URL");
    }
}

/// The custom properties a block sets.
fn props(block: &str) -> BTreeSet<String> {
    block
        .lines()
        .filter_map(|l| l.trim().strip_prefix("--"))
        .filter_map(|l| l.split(':').next())
        .map(|p| p.to_string())
        .collect()
}

/// The body of the first `{ ... }` after `marker` (one level of nesting).
fn block_after(css: &str, marker: &str) -> String {
    let start = css.find(marker).unwrap_or_else(|| panic!("{marker} missing")) + marker.len();
    let open = css[start..].find('{').unwrap() + start + 1;
    let mut depth = 1;
    for (i, c) in css[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return css[open..open + i].to_string();
                }
            }
            _ => {}
        }
    }
    panic!("unclosed block after {marker}");
}

#[test]
fn the_light_theme_is_complete_and_identical_in_both_places() {
    let css = read("static/app.css");
    let chosen = block_after(&css, ":root[data-theme=\"light\"]");
    let system = block_after(&css, ":root:not([data-theme])");
    let norm = |s: &str| s.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n");
    assert_eq!(norm(&chosen), norm(&system), "the two light blocks drifted apart");

    // Every color role the dark theme defines, light redefines.
    let dark = props(&block_after(&css, ":root {"));
    let roles = [
        "brand",
        "on-brand",
        "canvas",
        "surface",
        "surface-raised",
        "surface-sunken",
        "text",
        "text-muted",
        "text-faint",
        "line",
        "line-strong",
        "focus",
        "positive",
        "danger",
        "warning",
        "scrim",
        "shadow-raised",
        "shadow-overlay",
        "accent-hero",
        "accent-card",
        "accent-player",
    ];
    let light = props(&chosen);
    for r in roles {
        assert!(dark.contains(r), "dark lacks --{r}");
        assert!(light.contains(r), "light lacks --{r}");
    }
}

#[test]
fn htmx_is_the_vetted_build() {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("static/htmx.min.js")).unwrap();
    let hex: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hex, "d6fdc75f204e6bdefa99b69bf1e6d4ac69b8a364f77929f45c13476b4000f717", "htmx 2.0.11 as vetted");
}
