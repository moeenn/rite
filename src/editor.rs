//! Editing commands on a text buffer. Columns are counted in characters,
//! as GTK counts line offsets.

use relm4::gtk::{self, prelude::*};

pub const TAB_WIDTH: usize = 4;

/// The text of `line`, without its line ending.
pub fn line_text(buffer: &gtk::TextBuffer, line: i32) -> Option<String> {
    let start = buffer.iter_at_line(line)?;
    let mut end = start;
    // Already at the line end, this would move on to the next line's end.
    if !end.ends_line() {
        end.forward_to_line_end();
    }
    Some(buffer.text(&start, &end, true).into())
}

fn cursor(buffer: &gtk::TextBuffer) -> gtk::TextIter {
    buffer.iter_at_mark(&buffer.get_insert())
}

/// The selected lines (or the cursor's line). A selection ending at the
/// start of a line does not take that line.
fn selected_lines(buffer: &gtk::TextBuffer) -> (i32, i32) {
    let (lo, hi) = buffer.selection_bounds().unwrap_or_else(|| {
        let c = cursor(buffer);
        (c, c)
    });
    let mut last = hi.line();
    if hi.starts_line() && hi.line() > lo.line() {
        last -= 1;
    }
    (lo.line(), last)
}

fn closer(open: char) -> Option<char> {
    Some(match open {
        '(' => ')',
        '{' => '}',
        '[' => ']',
        '"' => '"',
        '\'' => '\'',
        _ => return None,
    })
}

/// Types a character, auto-closing pairs and typing over an existing closer.
/// A quote typed over a selection wraps it instead of replacing it, as does
/// `*` in markdown; the text stays selected, so a second `*` makes `**bold**`.
/// Returns false when the character is left for the view to insert.
pub fn insert_char(buffer: &gtk::TextBuffer, c: char, markdown: bool) -> bool {
    if (matches!(c, '"' | '\'' | '`') || (markdown && c == '*'))
        && let Some((start, end)) = buffer.selection_bounds()
    {
        wrap_selection(buffer, c, start, end);
        return true;
    }
    let pos = cursor(buffer);
    let next = (!pos.ends_line()).then(|| pos.char());
    let prev = (!pos.starts_line()).then(|| {
        let mut p = pos;
        p.backward_char();
        p.char()
    });
    let selecting = buffer.has_selection();

    let is_closer = matches!(c, ')' | '}' | ']' | '"' | '\'');
    if !selecting && is_closer && next == Some(c) {
        let mut after = pos;
        after.forward_char();
        buffer.place_cursor(&after);
        return true;
    }

    let quote = c == '"' || c == '\'';
    let word_before = prev.is_some_and(|p| p.is_alphanumeric() || p == '_');
    let word_after = next.is_some_and(|n| n.is_alphanumeric() || n == '_');
    match closer(c) {
        Some(close) if !selecting && !word_after && !(quote && word_before) => {
            buffer.begin_user_action();
            buffer.insert_at_cursor(&format!("{c}{close}"));
            let mut inside = cursor(buffer);
            inside.backward_char();
            buffer.place_cursor(&inside);
            buffer.end_user_action();
            true
        }
        _ => false,
    }
}

/// Puts `quote` on both sides of the selected text and keeps that text selected.
fn wrap_selection(buffer: &gtk::TextBuffer, quote: char, mut start: gtk::TextIter, mut end: gtk::TextIter) {
    let forward = cursor(buffer) == end;
    let text = buffer.text(&start, &end, true);
    let from = start.offset() + 1;
    let to = from + text.chars().count() as i32;
    buffer.begin_user_action();
    buffer.delete(&mut start, &mut end);
    buffer.insert(&mut start, &format!("{quote}{text}{quote}"));
    buffer.end_user_action();
    let (from, to) = (buffer.iter_at_offset(from), buffer.iter_at_offset(to));
    if forward {
        buffer.select_range(&to, &from);
    } else {
        buffer.select_range(&from, &to);
    }
}

/// Ctrl+Backspace: delete the whitespace and the word before the cursor.
/// When only whitespace precedes the cursor, delete just that whitespace.
pub fn delete_word(buffer: &gtk::TextBuffer) {
    if buffer.has_selection() {
        buffer.delete_selection(true, true);
        return;
    }
    let mut end = cursor(buffer);
    let mut start = end;
    start.set_line_offset(0);
    let before: Vec<char> = buffer.text(&start, &end, true).chars().collect();
    if before.is_empty() {
        buffer.backspace(&mut end, true, true);
        return;
    }

    let mut n = 0;
    let mut rest = before.iter().rev().peekable();
    while rest.next_if(|c| c.is_whitespace()).is_some() {
        n += 1;
    }
    if let Some(&&first) = rest.peek() {
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let class = is_word(first);
        while rest.next_if(|c| !c.is_whitespace() && is_word(**c) == class).is_some() {
            n += 1;
        }
    }
    let mut start = end;
    start.backward_chars(n);
    buffer.begin_user_action();
    buffer.delete(&mut start, &mut end);
    buffer.end_user_action();
}

/// Markdown list marker at the start of `rest` (the line after its
/// indentation): its length and the marker for the next item. Tasks
/// (`- [ ]`), bullets (`-`, `*`) and numbers (`1.`) count, each followed by a
/// space or the line end, so `**bold**` and `---` are not lists.
fn list_marker(rest: &str) -> Option<(usize, String)> {
    let ends_at = |n: usize| rest.len() == n || rest[n..].starts_with(' ');
    if ["- [ ]", "- [x]", "- [X]"].iter().any(|m| rest.starts_with(m)) && ends_at(5) {
        return Some((5, "- [ ] ".into()));
    }
    for bullet in ["-", "*"] {
        if rest.starts_with(bullet) && ends_at(1) {
            return Some((1, format!("{bullet} ")));
        }
    }
    let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 && rest[digits..].starts_with('.') && ends_at(digits + 1) {
        return Some((digits + 1, format!("{} ", &rest[..=digits])));
    }
    None
}

/// How far Tab / Shift+Tab move the markdown list item on the cursor's line:
/// three spaces for numbered items, two for the rest. Tab (`indent`) only
/// counts right after the marker and its space, as in `- |` or `1. |`.
pub fn list_step(buffer: &gtk::TextBuffer, indent: bool) -> Option<usize> {
    if buffer.has_selection() {
        return None;
    }
    let pos = cursor(buffer);
    let line = line_text(buffer, pos.line())?;
    let lead = line.chars().take_while(|c| *c == ' ').count();
    let rest = &line[lead..];
    let (len, _) = list_marker(rest)?;
    // The marker is ASCII, so its byte length is its length in characters.
    if indent && !(rest.len() > len && pos.line_offset() as usize == lead + len + 1) {
        return None;
    }
    Some(if rest.starts_with(|c: char| c.is_ascii_digit()) { 3 } else { 2 })
}

/// Break the line and keep the indentation of the line being left. In
/// markdown, a list item continues with a new item on the next line.
pub fn enter_with_indent(buffer: &gtk::TextBuffer, markdown: bool) {
    buffer.begin_user_action();
    buffer.delete_selection(true, true);
    let pos = cursor(buffer);
    let line = line_text(buffer, pos.line()).unwrap_or_default();
    let col = pos.line_offset() as usize;
    let split = line.char_indices().nth(col).map_or(line.len(), |(i, _)| i);
    let (before, after) = line.split_at(split);
    let indent = before.chars().take_while(|c| *c == ' ').count();
    // The marker must be before the cursor.
    let item = markdown
        .then(|| {
            let rest = &line[indent..];
            list_marker(rest)
                .filter(|(len, _)| col >= indent + len)
                .map(|(len, next)| (next, rest[len..].trim().is_empty()))
        })
        .flatten();

    match item {
        // Enter on an empty item ends the list: drop the marker.
        Some((_, true)) => {
            let mut start = pos;
            start.set_line_offset(indent as i32);
            let mut end = start;
            end.forward_to_line_end();
            buffer.delete(&mut start, &mut end);
        }
        // `{|}` becomes an indented empty line with `}` two lines down.
        _ if before.ends_with('{') && after.starts_with('}') => {
            buffer.insert_at_cursor(&format!("\n{}", " ".repeat(indent + TAB_WIDTH)));
            let inside = buffer.create_mark(None, &cursor(buffer), true);
            buffer.insert_at_cursor(&format!("\n{}", " ".repeat(indent)));
            buffer.place_cursor(&buffer.iter_at_mark(&inside));
            buffer.delete_mark(&inside);
        }
        item => {
            let next = item.map(|(next, _)| next).unwrap_or_default();
            buffer.insert_at_cursor(&format!("\n{}{next}", " ".repeat(indent)));
        }
    }
    buffer.end_user_action();
}

/// Tab / Shift+Tab over the selected lines (or the current line).
pub fn shift_indent(buffer: &gtk::TextBuffer, indent: bool, width: usize) {
    let (first, last) = selected_lines(buffer);
    buffer.begin_user_action();
    for line in first..=last {
        let Some(mut start) = buffer.iter_at_line(line) else { break };
        let text = line_text(buffer, line).unwrap_or_default();
        if indent {
            if !text.is_empty() {
                buffer.insert(&mut start, &" ".repeat(width));
            }
        } else {
            let n = text.chars().take(width).take_while(|c| *c == ' ').count();
            let mut end = start;
            end.forward_chars(n as i32);
            buffer.delete(&mut start, &mut end);
        }
    }
    buffer.end_user_action();
}

/// Alt+Up / Alt+Down: moves the selected lines (or the current line) past
/// their neighbour and re-indents them to fit their new surroundings.
pub fn move_lines(buffer: &gtk::TextBuffer, up: bool) {
    let (first, last) = selected_lines(buffer);
    if (up && first == 0) || (!up && last + 1 >= buffer.line_count()) {
        return;
    }
    // The block and the neighbour it moves past.
    let (from, to) = if up { (first - 1, last) } else { (first, last + 1) };
    let mut texts: Vec<String> = (from..=to).map(|l| line_text(buffer, l).unwrap_or_default()).collect();

    let (new_first, new_last) = if up {
        let moved = texts.remove(0);
        texts.push(moved);
        (0, texts.len() - 2)
    } else {
        let moved = texts.pop().unwrap_or_default();
        texts.insert(0, moved);
        (1, texts.len() - 1)
    };

    // Indent the block like the code above it: one level deeper after an
    // opening bracket or colon, one level less when it starts by closing one.
    let leading = |t: &str| t.chars().take_while(|c| *c == ' ').count();
    let above = texts[..new_first]
        .iter()
        .rev()
        .cloned()
        .chain((0..from).rev().filter_map(|l| line_text(buffer, l)))
        .find(|t| !t.trim().is_empty());
    let mut target = above.map_or(0, |t| {
        let opens = t.trim_end().ends_with(['{', '(', '[', ':']);
        leading(&t) + if opens { TAB_WIDTH } else { 0 }
    });
    let head = texts[new_first..=new_last].iter().find(|t| !t.trim().is_empty());
    let current = head.map_or(0, |t| leading(t));
    if head.is_some_and(|t| t.trim_start().starts_with(['}', ')', ']'])) {
        target = target.saturating_sub(TAB_WIDTH);
    }

    let mut shift = vec![0isize; texts.len()];
    for i in new_first..=new_last {
        if texts[i].trim().is_empty() {
            continue;
        }
        if target >= current {
            let n = target - current;
            texts[i].insert_str(0, &" ".repeat(n));
            shift[i] = n as isize;
        } else {
            let n = (current - target).min(leading(&texts[i]));
            texts[i].drain(..n);
            shift[i] = -(n as isize);
        }
    }

    // The cursor and selection, as (line, column), follow their lines. A
    // selection ending at the start of the next line moves along with it.
    let moved = |it: gtk::TextIter| {
        let line = if up { it.line() - 1 } else { it.line() + 1 };
        let shift = usize::try_from(line - from).ok().and_then(|i| shift.get(i)).copied().unwrap_or(0);
        (line, (it.line_offset() as isize + shift).max(0) as i32)
    };
    let insert = moved(cursor(buffer));
    let bound = moved(buffer.iter_at_mark(&buffer.selection_bound()));

    let Some(mut start) = buffer.iter_at_line(from) else { return };
    let Some(mut end) = buffer.iter_at_line(to) else { return };
    if !end.ends_line() {
        end.forward_to_line_end();
    }
    buffer.begin_user_action();
    buffer.delete(&mut start, &mut end);
    buffer.insert(&mut start, &texts.join("\n"));
    buffer.end_user_action();
    let at = |(line, col): (i32, i32)| {
        let mut it = buffer.iter_at_line(line).unwrap_or_else(|| buffer.end_iter());
        let len = line_text(buffer, line).map_or(0, |t| t.chars().count() as i32);
        it.forward_chars(col.min(len));
        it
    };
    buffer.select_range(&at(insert), &at(bound));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A buffer holding `text`, with `|` marking the cursor and `«` the
    /// selection's other end, if any.
    fn buffer(text: &str) -> gtk::TextBuffer {
        gtk::init().expect("gtk needs a display; try GDK_BACKEND=broadway");
        let buffer = gtk::TextBuffer::new(None);
        buffer.set_text(&text.replace(['|', '«'], ""));
        let offset = |mark: char| {
            let i = text.find(mark)?;
            let before = text[..i].chars().filter(|c| !matches!(c, '|' | '«')).count();
            Some(buffer.iter_at_offset(before as i32))
        };
        let insert = offset('|').unwrap();
        buffer.select_range(&insert, &offset('«').unwrap_or(insert));
        buffer
    }

    /// The text with the cursor and selection marked as `buffer` takes them.
    fn shown(buffer: &gtk::TextBuffer) -> String {
        let (start, end) = buffer.bounds();
        let mut text: Vec<char> = buffer.text(&start, &end, true).chars().collect();
        let insert = buffer.iter_at_mark(&buffer.get_insert()).offset() as usize;
        let bound = buffer.iter_at_mark(&buffer.selection_bound()).offset() as usize;
        if bound != insert {
            text.insert(bound, '«');
        }
        text.insert(insert + usize::from(bound != insert && bound < insert), '|');
        text.into_iter().collect()
    }

    fn typed(text: &str, c: char, markdown: bool) -> String {
        let b = buffer(text);
        // Otherwise the view types it over the selection.
        if !insert_char(&b, c, markdown) {
            b.delete_selection(true, true);
            b.insert_interactive_at_cursor(&c.to_string(), true);
        }
        shown(&b)
    }

    #[test]
    fn editing() {
        // Pairs close, closers are typed over, words and selections are respected.
        assert_eq!(typed("a |", '(', false), "a (|)");
        assert_eq!(typed("f(|)", ')', false), "f()|");
        assert_eq!(typed("|word", '(', false), "(|word");
        assert_eq!(typed("it|", '\'', false), "it'|");
        assert_eq!(typed("say «hi|", '"', false), "say \"«hi|\"");
        assert_eq!(typed("«bold|", '*', true), "*«bold|*");
        assert_eq!(typed("«bold|", '*', false), "*|");

        let enter = |text: &str, markdown: bool| {
            let b = buffer(text);
            enter_with_indent(&b, markdown);
            shown(&b)
        };
        assert_eq!(enter("    let x = 1;|", false), "    let x = 1;\n    |");
        assert_eq!(enter("fn f() {|}", false), "fn f() {\n    |\n}");
        assert_eq!(enter("  - item|", true), "  - item\n  - |");
        assert_eq!(enter("9. item|", true), "9. item\n9. |");
        assert_eq!(enter("- [x] done|", true), "- [x] done\n- [ ] |");
        assert_eq!(enter("  - |", true), "  |");
        assert_eq!(enter("- item|", false), "- item\n|");

        let delete = |text: &str| {
            let b = buffer(text);
            delete_word(&b);
            shown(&b)
        };
        assert_eq!(delete("foo bar_baz  |"), "foo |");
        assert_eq!(delete("x = a.b|"), "x = a.|");
        assert_eq!(delete("a\n    |"), "a\n|");
        assert_eq!(delete("a\n|"), "a|");

        let shift = |text: &str, indent: bool, width: usize| {
            let b = buffer(text);
            shift_indent(&b, indent, width);
            shown(&b)
        };
        assert_eq!(shift("«a\nb\n|c", true, 4), "    «a\n    b\n|c");
        assert_eq!(shift("  x|", false, 4), "x|");
        assert_eq!(shift("\n|", true, 4), "\n|");
        assert_eq!(list_step(&buffer("- |x"), true), Some(2));
        assert_eq!(list_step(&buffer("1. |x"), true), Some(3));
        assert_eq!(list_step(&buffer("-| x"), true), None);

        let moved = |text: &str, up: bool| {
            let b = buffer(text);
            move_lines(&b, up);
            shown(&b)
        };
        assert_eq!(moved("fn f() {\n}\nx|;", true), "fn f() {\n    x|;\n}");
        assert_eq!(moved("a\nb|\nc", false), "a\nc\nb|");
        assert_eq!(moved("a|\nb", true), "a|\nb");
        assert_eq!(moved("«a\n|b\nc", false), "b\n«a\n|c");
    }
}
