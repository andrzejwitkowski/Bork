//! Map Bork parse and semantic errors to LSP diagnostics; hover + arena dump helpers.

use crate::codegen_gate::gate;
use crate::dump::dump_arenas;
use crate::frontend;
use crate::sema::{ArenaNode, ArenaReport, BindingInfo};
use tower_lsp::lsp_types::{CompletionItem, CompletionItemKind, Diagnostic as LspDiagnostic, DiagnosticSeverity, Position, Range};

/// Line starts for LSP UTF-16 positions.
pub struct SourceMap<'a> {
    source: &'a str,
    line_starts: Vec<usize>,
}

impl<'a> SourceMap<'a> {
    pub fn new(source: &'a str) -> Self {
        let mut line_starts = vec![0];
        for (i, ch) in source.char_indices() {
            if ch == '\n' {
                line_starts.push(i + ch.len_utf8());
            }
        }
        Self {
            source,
            line_starts,
        }
    }

    fn line_range(&self, line: usize) -> Option<(usize, usize)> {
        let start = *self.line_starts.get(line)?;
        let end = self
            .line_starts
            .get(line + 1)
            .copied()
            .unwrap_or(self.source.len());
        Some((start, end))
    }

    fn line_body(&self, line: usize) -> Option<(usize, &'a str)> {
        let (start, end) = self.line_range(line)?;
        let body = self.source[start..end]
            .strip_suffix('\n')
            .unwrap_or(&self.source[start..end]);
        Some((start, body))
    }

    pub fn offset_to_position(&self, byte_offset: usize) -> Position {
        let offset = byte_offset.min(self.source.len());
        let line = match self.line_starts.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let start = self.line_starts[line];
        let mut character = 0u32;
        for ch in self.source[start..offset].chars() {
            if ch == '\n' {
                break;
            }
            character += ch.len_utf16() as u32;
        }
        Position {
            line: line as u32,
            character,
        }
    }

    pub fn position_to_offset(&self, position: Position) -> Option<usize> {
        let (start, line_body) = self.line_body(position.line as usize)?;
        let mut utf16 = 0u32;
        for (i, ch) in line_body.char_indices() {
            if utf16 >= position.character {
                return Some(start + i);
            }
            utf16 += ch.len_utf16() as u32;
        }
        if position.character <= utf16 {
            Some(start + line_body.len())
        } else if position.line as usize + 1 >= self.line_starts.len() {
            Some(self.source.len())
        } else {
            None
        }
    }

    pub fn word_at(&self, position: Position) -> Option<String> {
        let (_, line_text) = self.line_body(position.line as usize)?;
        let mut utf16 = 0u32;
        let mut byte = 0usize;
        for ch in line_text.chars() {
            if utf16 >= position.character {
                break;
            }
            utf16 += ch.len_utf16() as u32;
            byte += ch.len_utf8();
        }
        let mut s = byte.min(line_text.len());
        while s > 0 {
            let prev = line_text[..s].chars().next_back()?;
            if prev.is_ascii_alphanumeric() || prev == '_' {
                s -= prev.len_utf8();
            } else {
                break;
            }
        }
        let mut e = byte.min(line_text.len());
        while e < line_text.len() {
            let c = line_text[e..].chars().next()?;
            if c.is_ascii_alphanumeric() || c == '_' {
                e += c.len_utf8();
            } else {
                break;
            }
        }
        (s < e).then(|| line_text[s..e].to_string())
    }
}

pub fn byte_offset_to_position(source: &str, byte_offset: usize) -> Position {
    SourceMap::new(source).offset_to_position(byte_offset)
}

fn byte_range(source: &str, start: usize, end: usize) -> Range {
    let map = SourceMap::new(source);
    let start = start.min(source.len());
    let mut end = end.min(source.len()).max(start);
    if end == start && end < source.len() {
        end += source[end..].chars().next().map_or(0, char::len_utf8);
    }
    Range {
        start: map.offset_to_position(start),
        end: map.offset_to_position(end),
    }
}

fn frontend_diagnostic_to_lsp(source: &str, diagnostic: &crate::diag::Diagnostic) -> LspDiagnostic {
    let range = diagnostic
        .span
        .map(|s| byte_range(source, s.start, s.end))
        .unwrap_or_else(|| byte_range(source, 0, 0));
    let severity = match diagnostic.severity {
        crate::diag::Severity::Error => DiagnosticSeverity::ERROR,
        crate::diag::Severity::Warning => DiagnosticSeverity::WARNING,
    };
    LspDiagnostic {
        range,
        severity: Some(severity),
        source: Some("bork".into()),
        message: std::iter::once(format!("{}: {}", diagnostic.phase, diagnostic.message))
            .chain(diagnostic.notes.iter().map(|note| format!("note: {}", note.message)))
            .collect::<Vec<_>>()
            .join("\n"),
        ..LspDiagnostic::default()
    }
}

/// One `frontend::check` run, rendered for LSP.
pub struct Analysis {
    report: Option<ArenaReport>,
    diagnostics: Vec<LspDiagnostic>,
    members: crate::typeck::MemberResolutions,
    tcx: crate::ty::TyCtx,
    node_index: Vec<(crate::span::Span, crate::span::AstId)>,
}

impl Analysis {
    pub fn diagnostics(&self) -> &[LspDiagnostic] {
        &self.diagnostics
    }

    pub fn report(&self) -> Option<&ArenaReport> {
        self.report.as_ref()
    }
}

pub fn analyze_source(source: &str) -> Analysis {
    let result = frontend::check(source);
    let mut diagnostics: Vec<LspDiagnostic> = result
        .diagnostics
        .iter()
        .chain(&result.warnings)
        .map(|diagnostic| frontend_diagnostic_to_lsp(source, diagnostic))
        .collect();
    if let Some(hir) = &result.hir {
        for diagnostic in gate(hir, result.report.as_ref().expect("clean check produces arenas"), &result.tcx) {
            diagnostics.push(frontend_diagnostic_to_lsp(source, &diagnostic));
        }
    }
    Analysis {
        report: result.report,
        diagnostics,
        members: result.members,
        tcx: result.tcx,
        node_index: result.node_index,
    }
}

pub fn diagnostics_for_source(source: &str) -> Vec<LspDiagnostic> {
    analyze_source(source).diagnostics
}

pub fn dump_from_analysis(analysis: &Analysis) -> Result<String, String> {
    let Some(report) = analysis.report() else {
        return Err(analysis
            .diagnostics
            .first()
            .map(|d| d.message.clone())
            .unwrap_or_else(|| "parse error".into()));
    };
    let mut text = dump_arenas(report);
    if !analysis.diagnostics.is_empty() {
        text.push_str("\n# semantic errors\n");
        for d in &analysis.diagnostics {
            text.push_str(&format!("# {}\n", d.message));
        }
    }
    Ok(text)
}

pub fn dump_arenas_for_source(source: &str) -> Result<String, String> {
    dump_from_analysis(&analyze_source(source))
}

fn span_contains(span: crate::span::Span, offset: usize) -> bool {
    let end = span.end.max(span.start.saturating_add(1));
    offset >= span.start && offset < end
}

fn find_span_hit<'a>(
    node: &'a ArenaNode,
    name: &str,
    offset: usize,
) -> Option<(&'a str, &'a BindingInfo)> {
    for child in &node.children {
        if let Some(hit) = find_span_hit(child, name, offset) {
            return Some(hit);
        }
    }
    let in_list = |list: &'a [BindingInfo]| {
        list.iter().find_map(|b| {
            (b.name == name && b.span.is_some_and(|s| span_contains(s, offset)))
                .then_some((node.label.as_str(), b))
        })
    };
    in_list(&node.observations).or_else(|| in_list(&node.bindings))
}

/// Hover line for a `Ref<T>` (RFC 0008 section 3.2); `ArenaRef<T>` makes no such promise.
const REF_GUARANTEE: &str = "Guarantee: `Ref<T>` keeps its target alive while the handle is reachable";

pub fn hover_for_analysis(
    report: &ArenaReport,
    source: &str,
    position: Position,
) -> Option<String> {
    let map = SourceMap::new(source);
    let name = map.word_at(position)?;
    let offset = map.position_to_offset(position)?;
    for root in &report.roots {
        if let Some((arena, info)) = find_span_hit(root, &name, offset) {
            let own = info.ownership.hover_label();
            let ty = info
                .ty
                .as_ref()
                .map(|ty| ty.to_string())
                .unwrap_or_else(|| "<unknown>".into());
            let guarantee = if matches!(info.ty, Some(crate::ast::Type::AdapRef { .. })) { format!("\n{REF_GUARANTEE}") } else { String::new() };
            return Some(format!(
                "`{name}` in arena `{arena}`\nType: `{ty}`\nOwnership: {own}{guarantee}"
            ));
        }
    }
    None
}

pub fn hover_for_source(source: &str, position: Position) -> Option<String> {
    hover_for_analysis(analyze_source(source).report()?, source, position)
}

/// Hover for a binding (via the arena report) or, failing that, a class member.
pub fn hover(analysis: &Analysis, source: &str, position: Position) -> Option<String> {
    analysis
        .report()
        .and_then(|report| hover_for_analysis(report, source, position))
        .or_else(|| member_hover(analysis, source, position))
        .or_else(|| builtin_hover(source, position))
}

fn builtin_hover(source: &str, position: Position) -> Option<String> {
    let word = SourceMap::new(source).word_at(position)?;
    crate::builtins::hover_doc(&word).map(str::to_string)
}

fn member_hover(
    analysis: &Analysis,
    source: &str,
    position: Position,
) -> Option<String> {
    use crate::typeck::MemberRef;
    let map = SourceMap::new(source);
    let word = map.word_at(position)?;
    let offset = map.position_to_offset(position)?;
    analysis
        .node_index
        .iter()
        .filter_map(|(span, id)| Some((span, analysis.members.get(id)?)))
        .filter(|(span, member)| {
            span_contains(**span, offset)
                // `recv.name` is keyed by the whole expression; only the field token itself is the field.
                && !matches!(member, MemberRef::ObjectField { name, .. } if offset < span.end.saturating_sub(name.len()))
                && match member {
                    MemberRef::Field { name, .. }
                    | MemberRef::ObjectField { name, .. }
                    | MemberRef::Method { name, .. }
                    | MemberRef::Constant { name, .. } => *name == word,
                }
        })
        .min_by_key(|(span, _)| span.end - span.start)
        .map(|(_, member)| match member {
            MemberRef::Field { class, name, ty, .. } | MemberRef::ObjectField { class, name, ty } => {
                let shown = analysis.tcx.display(*ty);
                let guarantee = if analysis.tcx.is_adap_ref(*ty) { format!("\n{REF_GUARANTEE}") } else { String::new() };
                let via = if matches!(member, MemberRef::Field { .. }) { " (via `this`)" } else { "" };
                format!("field `{name}` of `{class}`{via}\nType: `{shown}`{guarantee}")
            }
            MemberRef::Method { signature, .. } => format!("`{signature}`"),
            MemberRef::Constant { name, ty, value } => {
                let ty = analysis.tcx.display(*ty);
                format!("const `{name}`\nType: `{ty}`\nValue: `{value}`")
            }
        })
}

/// Whether `offset` lies inside a string literal or a `//` comment (Bork has no block comments).
fn in_string_or_comment(source: &str, offset: usize) -> bool {
    let (mut in_string, mut in_comment, mut escaped) = (false, false, false);
    let bytes = source.as_bytes();
    for i in 0..offset {
        let b = bytes[i];
        if in_comment {
            in_comment = b != b'\n';
        } else if in_string {
            in_string = escaped || b != b'"';
            escaped = !escaped && b == b'\\';
        } else if b == b'"' {
            in_string = true;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            in_comment = true;
        }
    }
    in_string || in_comment
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The trimmed end of `bytes[..end]` (whitespace dropped).
fn trim_end(bytes: &[u8], mut end: usize) -> usize {
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    end
}

/// The identifier ending at `end`, as `(start, name)`.
fn word_before(source: &str, end: usize) -> Option<(usize, &str)> {
    let bytes = source.as_bytes();
    let mut start = end;
    while start > 0 && is_word(bytes[start - 1]) {
        start -= 1;
    }
    (start < end && !bytes[start].is_ascii_digit()).then(|| (start, &source[start..end]))
}

/// The `<` at `lt` opens type arguments: after `::`, or after a constructor that itself stands in a type position.
/// Returns that constructor's name (the word before `::` for a turbofish).
fn type_args_open(source: &str, lt: usize) -> Option<&str> {
    let bytes = source.as_bytes();
    let before = trim_end(bytes, lt);
    if before >= 2 && &bytes[before - 2..before] == b"::" {
        // `Vec::<` / `f::<`: the arguments are types; the constructor name is the word before `::`.
        let name = word_before(source, trim_end(bytes, before - 2)).map_or("", |(_, name)| name);
        return Some(name);
    }
    let (start, name) = word_before(source, before)?;
    in_type_position(source, start).then_some(name)
}

/// Whether a type may start at `at`: after a single `:`, or as an argument of type arguments.
fn in_type_position(source: &str, at: usize) -> bool {
    let bytes = source.as_bytes();
    let end = trim_end(bytes, at);
    match end.checked_sub(1).map(|i| bytes[i]) {
        // `::` is a path and `?:` the elvis operator; neither starts a type.
        Some(b':') => !(end >= 2 && matches!(bytes[end - 2], b':' | b'?')),
        Some(b'<') => type_args_open(source, end - 1).is_some(),
        Some(b',') => enclosing_lt(source, end - 1).is_some_and(|lt| type_args_open(source, lt).is_some()),
        _ => false,
    }
}

/// The nearest unclosed `<` before `at`, stopping at any other unclosed bracket or statement end.
fn enclosing_lt(source: &str, at: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut depth = 0usize;
    for i in (0..at).rev() {
        match bytes[i] {
            b'>' if i > 0 && bytes[i - 1] == b'-' => {} // `->`
            b'>' => depth += 1,
            b'<' if depth > 0 => depth -= 1,
            b'<' => return Some(i),
            b'(' | b'{' | b'[' | b';' if depth == 0 => return None,
            _ => {}
        }
    }
    None
}

/// `Ref` / `ArenaRef` at a type position (syntactic: works on incomplete code).
pub fn completion_items(source: &str, position: Position) -> Option<Vec<CompletionItem>> {
    let map = SourceMap::new(source);
    let offset = map.position_to_offset(position)?;
    // `position_to_offset` clamps a column past the last line to EOF; a position outside the document gets nothing.
    if map.offset_to_position(offset) != position || in_string_or_comment(source, offset) {
        return None;
    }
    let (start, prefix) = word_before(source, offset).unwrap_or((offset, ""));
    let bytes = source.as_bytes();
    let before = trim_end(bytes, start);
    // The direct argument of a managed handle is never another managed handle.
    if before > 0 && matches!(bytes[before - 1], b'<' | b',') {
        let lt = if bytes[before - 1] == b'<' { Some(before - 1) } else { enclosing_lt(source, before - 1) };
        let name = type_args_open(source, lt?)?;
        if matches!(name, "Ref" | "ArenaRef") {
            return None;
        }
    }
    if !in_type_position(source, start) {
        return None;
    }
    let item = |label: &str, detail: &str| CompletionItem {
        label: label.into(),
        kind: Some(CompletionItemKind::CLASS),
        detail: Some(detail.into()),
        ..CompletionItem::default()
    };
    let items: Vec<_> = [
        item("Ref", "Ref<T>: keeps the target alive while the handle is reachable"),
        item("ArenaRef", "ArenaRef<T>: a plain arena handle"),
    ]
    .into_iter()
    .filter(|item| item.label.starts_with(prefix))
    .collect();
    (!items.is_empty()).then_some(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #463: `r?.field` over a `Ref` / `ArenaRef` field must neither panic nor report an error for a valid program.
    #[test]
    fn safe_access_to_a_managed_ref_field_is_not_an_error() {
        for (recv, field) in [("Ref", "Ref"), ("Ref", "ArenaRef"), ("ArenaRef", "Ref"), ("ArenaRef", "ArenaRef")] {
            let source = format!("class Parent {{ id: i32 }}\nclass Holder {{ id: i32\n parent: {field}<Parent> }}\nfun get(r: {recv}<Holder>): {field}<Parent> {{ return r?.parent }}\nfun main(): i32 {{\n val h = Holder(1, Parent(7))\n val r: {recv}<Holder> = h\n val p = get(r)\n return if val q = p {{ q.id }} else {{ 0 }}\n}}\n");
            let analysis = analyze_source(&source);
            assert!(analysis.report().is_some(), "{recv}/{field}");
            let errors: Vec<_> = analysis.diagnostics().iter().filter(|d| d.severity == Some(DiagnosticSeverity::ERROR)).collect();
            assert!(errors.is_empty(), "{recv}/{field}: {errors:?}");
            let dump = dump_arenas_for_source(&source).expect("dump");
            assert!(!dump.contains("# semantic errors"), "{recv}/{field}:\n{dump}");
        }
    }

    const METHOD_SRC: &str = "class Point {\n    x: i32\n    fun sum(k: i32): i32 {\n        return this.x + x + k\n    }\n}\nfun main(): i32 {\n    val p = Point(1)\n    return p.sum(2)\n}\n";

    const CONST_SRC: &str = "const PORT: i32 = 8080\nfun a(): i32 { return PORT }\nfun b(PORT: i32): i32 { return PORT }\n";

    #[test]
    fn hover_on_constant_declaration_and_use_shows_type_and_value() {
        for nth in [0, 1] {
            let h = hover_at(CONST_SRC, "PORT", nth);
            assert!(h.contains("const `PORT`") && h.contains("i32") && h.contains("8080"), "{h}");
        }
    }

    #[test]
    fn hover_on_shadowed_constant_is_not_the_constant() {
        let h = hover_at(CONST_SRC, "PORT", 3);
        assert!(!h.contains("const `PORT`"), "{h}");
    }

    fn hover_at(source: &str, needle: &str, nth: usize) -> String {
        let offset = source.match_indices(needle).nth(nth).expect("needle").0;
        let analysis = analyze_source(source);
        hover(&analysis, source, byte_offset_to_position(source, offset)).expect("hover")
    }

    const BUILTIN_SRC: &str = "class Node {\n    id: i32\n}\nfun main(): i32 {\n    val n = Node(1)\n    val r: ArenaRef<Node> = n\n    var v = Vec::<ArenaRef<Node>>()\n    v.push(r)\n    return strongCount(r) + weakCount(r) + v.len()\n}\n";

    #[test]
    fn hover_on_ref_count_builtins_shows_signature() {
        let strong = hover_at(BUILTIN_SRC, "strongCount", 0);
        assert!(strong.contains("strongCount(r: ArenaRef<T>): i32"), "{strong}");
        let weak = hover_at(BUILTIN_SRC, "weakCount", 0);
        assert!(weak.contains("child arenas"), "{weak}");
    }

    #[test]
    fn hover_on_vec_method_shows_signature() {
        let push = hover_at(BUILTIN_SRC, "push", 0);
        assert!(push.contains("Vec<ArenaRef<Node>>.push"), "{push}");
        let len = hover_at(BUILTIN_SRC, "len", 0);
        assert!(len.contains("Vec<ArenaRef<Node>>.len"), "{len}");
    }

    #[test]
    fn hover_on_this_shows_borrow_of_class() {
        let h = hover_at(METHOD_SRC, "this", 0);
        assert!(h.contains("fun Point.sum"), "{h}");
        assert!(h.contains("&Point"), "{h}");
    }

    #[test]
    fn hover_on_bare_field_shows_field_via_this() {
        let h = hover_at(METHOD_SRC, "x + k", 0);
        assert!(h.contains("field `x` of `Point`"), "{h}");
        assert!(h.contains("i32"), "{h}");
    }

    #[test]
    fn hover_on_method_call_and_declaration_shows_signature() {
        for nth in [0, 1] {
            let h = hover_at(METHOD_SRC, "sum", nth);
            assert!(h.contains("fun Point.sum(k: i32): i32"), "{h}");
        }
    }

    #[test]
    fn move_this_diagnostic_has_range() {
        let source = "class P {\n    x: i32\n    fun f() {\n        val q = move this\n    }\n}\nfun main() {}\n";
        let diagnostics = diagnostics_for_source(source);
        let d = diagnostics
            .iter()
            .find(|d| d.message.contains("cannot move `this`"))
            .expect("diagnostic");
        assert_eq!(d.range.start.line, 3);
    }

    #[test]
    fn ascii_offset_maps_to_line_and_character() {
        let source = "fun main() {\n  return 1\n}";
        let offset = source.find('1').unwrap();
        assert_eq!(
            byte_offset_to_position(source, offset),
            Position {
                line: 1,
                character: 9
            }
        );
    }

    #[test]
    fn multibyte_utf8_counts_utf16_units() {
        let source = "val x = \"é𝄞\"\n";
        let offset = source.find('𝄞').unwrap();
        assert_eq!(
            byte_offset_to_position(source, offset),
            Position {
                line: 0,
                character: 10
            }
        );
    }

    #[test]
    fn bad_snippet_produces_nonempty_diagnostic_in_range() {
        let source = "fun main() {\n val x = (1 +\n)\n}";
        let diagnostics = diagnostics_for_source(source);
        assert_eq!(diagnostics.len(), 1);
        assert!(!diagnostics[0].message.is_empty());
        assert!(diagnostics[0].range.start.line <= diagnostics[0].range.end.line);
    }

    #[test]
    fn parse_error_points_at_the_offending_token() {
        let source = "fun main() {\n val x = (1 +\n)\n}";
        let diagnostics = diagnostics_for_source(source);
        let d = &diagnostics[0];
        assert!(d.message.starts_with("parse:"), "{d:?}");
        assert_eq!(d.range.start.line, 2, "{d:?}");
    }

    #[test]
    fn valid_sample_has_no_diagnostics() {
        assert!(diagnostics_for_source(crate::PROCESS_USER_SAMPLE).is_empty());
    }

    #[test]
    fn move_error_produces_sema_diagnostic() {
        let source = r#"
fun main() {
    var s: String = "hi"
    {
        val t = s
    }
}
"#;
        let diags = diagnostics_for_source(source);
        assert!(
            diags.iter().any(|d| d.message.contains("not Copy")),
            "{diags:?}"
        );
    }

    #[test]
    fn assign_to_outer_var_has_no_ownership_error() {
        let source = r#"
fun main() {
    var x: String = "old"
    {
        x = "new"
    }
}
"#;
        let diags = diagnostics_for_source(source);
        assert!(
            !diags.iter().any(|d| d.message.contains("not Copy")),
            "{diags:?}"
        );
    }

    #[test]
    fn ownership_and_type_diagnostics_are_reported_together() {
        let source = r#"
fun main(): i32 {
    var s: String = "a"
    val t = move s
    val u = s
    return 1 + "x"
}
"#;
        let diagnostics = diagnostics_for_source(source);
        assert!(
            diagnostics
                .iter()
                .any(|d| d.message.starts_with("ownership:")),
            "{diagnostics:?}"
        );
        assert!(
            diagnostics.iter().any(|d| d.message.starts_with("type:")),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn dump_arenas_for_sample_ok() {
        let text = dump_arenas_for_source(crate::MVP_SAMPLE).unwrap();
        assert!(text.contains("fun main"));
    }

    #[test]
    fn sema_diagnostic_points_at_use_not_decl() {
        let source = "fun main() {\n    var s: String = \"a\"\n    val s2: String = \"b\"\n    {\n        val t = s\n    }\n}\n";
        let diags = diagnostics_for_source(source);
        let d = diags
            .iter()
            .find(|d| d.message.contains("not Copy"))
            .expect("err");
        assert_eq!(d.range.start.line, 4, "{d:?}");
    }

    #[test]
    fn hover_for_analysis_uses_cached_report() {
        let source = "fun add(x: Int): Int {\n    return x\n}\n";
        let analysis = analyze_source(source);
        let report = analysis.report().expect("source parses");
        let x_off = source.find('x').unwrap();
        let pos = byte_offset_to_position(source, x_off);
        let hover = hover_for_analysis(report, source, pos).expect("hover");
        assert!(hover.contains("Ownership"), "{hover}");
        assert!(hover.contains("Type: `i32`"), "{hover}");
    }

    #[test]
    fn a_unit_vec_element_reports_a_codegen_error() {
        let diagnostics = analyze_source("fun main(): i32 {\n    var v = Vec::<()>()\n    return v.len()\n}").diagnostics;
        assert!(
            diagnostics
                .iter()
                .any(|d| d.message.contains("codegen:") && d.message.contains("unit")),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn hover_resolves_each_chained_binding_and_shadowed_outer_name() {
        let source = "class Node { next: ArenaRef<Node> }\nfun use(a: ArenaRef<Node>) {\n if val (a = a, b = a.next, c = b.next) { c.next } else { a }\n a\n}";
        let analysis = analyze_source(source);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}",
            analysis.diagnostics
        );
        let report = analysis.report().unwrap();
        for (text, offset, ty, arena) in [
            ("a = a", 0, "&Node", "IfValSome"),
            ("b = a", 0, "&Node", "IfValSome"),
            ("b = a", 4, "&Node", "IfValSome"),
            ("c = b", 0, "&Node", "IfValSome"),
            ("c = b", 4, "&Node", "IfValSome"),
            ("{ c.next", 2, "&Node", "IfValSome"),
            ("else { a", 7, "ArenaRef<Node>", "IfValNone"),
            ("a = a", 4, "ArenaRef<Node>", "fun use"),
        ] {
            let position = byte_offset_to_position(source, source.find(text).unwrap() + offset);
            let hover = hover_for_analysis(report, source, position).expect(text);
            assert!(hover.contains(&format!("Type: `{ty}`")), "{text}: {hover}");
            assert!(hover.contains(arena), "{text}: {hover}");
        }
    }

    #[test]
    fn chained_header_gate_checks_later_rhs() {
        let source = "class Node { next: ArenaRef<Node> }\nfun pick(c: bool, r: ArenaRef<Node>): ArenaRef<Node> { return r }\nfun use(r: ArenaRef<Node>, p: Node?, q: Node?) {\n if val (a = r, b = pick(p == q, r)) {} }";
        let diagnostics = analyze_source(source).diagnostics;
        assert!(
            diagnostics
                .iter()
                .any(|d| d.message.contains("codegen:") && d.message.contains("==")),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn hover_resolves_for_loop_binder() {
        let source = "fun main() {\n    for (i in 0..3) {\n        val x = i\n    }\n}\n";
        let i_off = source.find("(i ").unwrap() + 1;
        let pos = byte_offset_to_position(source, i_off);
        let hover = hover_for_source(source, pos).expect("hover");
        assert!(hover.contains("Ownership"), "{hover}");
    }

    const REF_SRC: &str = "class Node {\n    id: i32\n    parent: Ref<Node>\n    plain: ArenaRef<Node>\n    fun up(): i32 {\n        if val p = parent {\n            return p.id\n        }\n        if val q = plain {\n            return q.id\n        }\n        return 0\n    }\n}\nfun keep<T>(x: Ref<T>) {}\nfun main() {\n    val n = Node(1, None, None)\n    val r: Ref<Node> = n\n    val a: ArenaRef<Node> = n\n}\n";

    #[test]
    fn hover_states_the_ref_guarantee_only_for_ref() {
        for (needle, nth) in [("r: Ref<Node>", 0), ("x: Ref<T>", 0), ("parent {", 0)] {
            let h = hover_at(REF_SRC, needle, nth);
            assert!(h.contains("Guarantee: `Ref<T>` keeps its target alive"), "{needle}: {h}");
        }
        for needle in ["a: ArenaRef<Node>", "plain {"] {
            let h = hover_at(REF_SRC, needle, 0);
            assert!(!h.contains("Guarantee"), "{needle}: {h}");
        }
    }

    const CELL_SRC: &str = "class Node {\n    id: i32\n}\nclass Cell<T> {\n    value: T\n}\nfun main() {\n    val n = Node(1)\n    val r: Ref<Node> = n\n    val p: ArenaRef<Node> = n\n    val cell: Cell<Ref<Node>> = Cell(r)\n    val plain: Cell<ArenaRef<Node>> = Cell(p)\n    val a = cell.value\n    val b = plain.value\n}\n";

    #[test]
    fn hover_on_an_explicit_field_uses_the_resolved_field_type() {
        let h = hover_at(CELL_SRC, "value\n    val b", 0);
        assert!(h.contains("Type: `Ref<Node>`") && h.contains("Guarantee: `Ref<T>`"), "{h}");
        let h = hover_at(CELL_SRC, "value\n}", 0);
        assert!(h.contains("Type: `ArenaRef<Node>`") && !h.contains("Guarantee"), "{h}");
    }

    #[test]
    fn hover_on_a_field_named_like_its_receiver_picks_the_token_under_the_cursor() {
        let src = "class Node {\n    id: i32\n    node: Ref<Node>\n}\nfun main() {\n    val node = Node(1, None)\n    val x = node.node\n}\n";
        let analysis = analyze_source(src);
        let at = |needle: &str| byte_offset_to_position(src, src.find(needle).unwrap());
        // The member map keys `node.node` as one span: the receiver token must not get the field's hover.
        assert_eq!(member_hover(&analysis, src, at("node.node")), None);
        let field = member_hover(&analysis, src, at("node\n}")).expect("field hover");
        assert!(field.contains("Type: `Ref<Node>`") && field.contains("Guarantee"), "{field}");
        // The full hover agrees on both tokens.
        assert!(!hover_at(src, "node.node", 0).contains("Guarantee"));
        assert!(hover_at(src, "node\n}", 0).contains("Guarantee"));
    }

    /// Completion labels at the `|` in `text` (the marker is removed).
    fn complete(text: &str) -> Option<Vec<String>> {
        let offset = text.find('|').expect("marker");
        let source = text.replacen('|', "", 1);
        completion_items(&source, byte_offset_to_position(&source, offset))
            .map(|items| items.into_iter().map(|i| i.label).collect())
    }

    #[test]
    fn completion_offers_ref_and_arena_ref_in_type_positions() {
        for text in [
            "fun main() {\n    val r: |",
            "fun main() {\n    val r: Re|",
            "fun main() {\n    val r: Are|",
            "fun f(x: Re|)",
            "fun f(a: i32, x: Re|",
            "class C {\n    f: Re|\n}",
            "fun f(): Re|",
            "fun main() {\n    val v: Vec<Re|",
            "fun main() {\n    var v = Vec::<Re|",
            "fun main() {\n    val m: Map<String, Re|",
            "fun main() {\n    val m: Box<Vec<Re|",
        ] {
            // Only labels that start with the typed prefix are offered.
            let expected: &[&str] = match () {
                _ if text.contains("Are|") => &["ArenaRef"],
                _ if text.contains("Re|") => &["Ref"],
                _ => &["Ref", "ArenaRef"],
            };
            assert_eq!(complete(text), Some(expected.iter().map(|l| l.to_string()).collect()), "{text}");
        }
    }

    #[test]
    fn completion_stays_quiet_elsewhere() {
        for text in [
            "fun main() {\n    val r: Ref<Re|",
            "fun main() {\n    val r: ArenaRef<Re|",
            "fun main() {\n    val r: Node|",
            "fun main() {\n    val r: Xyz|",
            "fun main() {\n    val chosen = primary ?: Re|",
            "fun main() {\n    val chosen = primary ?:|",
            "fun main() {\n    val r = Re|",
            "fun main() {\n    if a < Re|",
            "fun main() {\n    f(a < b, Re|",
            "fun main() {\n    Foo::Re|",
            "fun main() {\n    val s = \"x: Re|",
            "fun main() {\n    // val r: Re|",
            "|",
        ] {
            assert_eq!(complete(text), None, "{text}");
        }
    }

    #[test]
    fn completion_rejects_positions_outside_the_document() {
        let source = "fun f(x: ";
        let at = |line, character| completion_items(source, Position { line, character });
        assert!(at(0, 9).is_some(), "the end of the text is a valid position");
        assert!(at(0, 10).is_none(), "past the end of the last line");
        assert!(at(1, 0).is_none(), "past the last line");
        assert!(at(7, 3).is_none());
        let multibyte = "fun f(x: é";
        for character in 0..16u32 {
            let _ = completion_items(multibyte, Position { line: 0, character });
        }
        assert!(completion_items("", Position { line: 0, character: 1 }).is_none());
    }

    #[test]
    fn lsp_diagnostics_carry_the_ref_messages_and_ranges() {
        let range_of = |source: &str, text: &str| {
            let d = diagnostics_for_source(source);
            let hits: Vec<_> = d.iter().filter(|d| d.message.contains(text)).collect();
            assert_eq!(hits.len(), 1, "{text}: {d:?}");
            hits[0].range
        };
        let span = |source: &str, needle: &str, nth: usize| {
            let start = source.match_indices(needle).nth(nth).expect("needle").0;
            Range { start: byte_offset_to_position(source, start), end: byte_offset_to_position(source, start + needle.len()) }
        };
        let bad = "fun main() {\n    val x: Ref<i32> = None\n}\n";
        assert_eq!(range_of(bad, "Ref target must be a non-nullable class or enum, got `i32`"), span(bad, "x", 0));
        let node = "class Node {\n    id: i32\n    fun m() {}\n}\nfun main() {\n    val r: Ref<Node> = None\n";
        let field = format!("{node}    r.id\n}}\n");
        assert_eq!(range_of(&field, "field access on `Ref<Node>` requires `if val`, `when`, or `?.`"), span(&field, "r.id", 0));
        let method = format!("{node}    r.m()\n}}\n");
        assert_eq!(range_of(&method, "method call on `Ref<Node>` requires `if val` or `when`"), span(&method, "r.m", 0));
    }
}
