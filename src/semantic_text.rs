use std::borrow::Cow;

const AGENT_HEADER: &str = "# AGENTS.md instructions for ";

/// Remove only balanced, whole-line harness containers outside fenced code.
/// Raw conversation text remains authoritative for lexical search and migration.
pub(super) fn clean(text: &str) -> Cow<'_, str> {
    let mut lines = text.split_inclusive('\n');
    let mut offset = 0;
    let mut kept = 0;
    let mut output: Option<String> = None;
    let mut fence = None;
    while let Some(line) = lines.next() {
        let start = offset;
        offset += line.len();
        let trimmed = line.trim_start();
        if let Some(marker) = trimmed
            .get(..3)
            .filter(|prefix| *prefix == "```" || *prefix == "~~~")
        {
            if fence.is_none() {
                fence = Some(marker);
            } else if fence == Some(marker) {
                fence = None;
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        let header = trimmed
            .get(..AGENT_HEADER.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(AGENT_HEADER));
        let tag = opening_tag(trimmed);
        let end = if header {
            Some(offset)
        } else if let Some(tag) = tag {
            if closes_inline(trimmed, tag) {
                Some(offset)
            } else {
                let mut lookahead = lines.clone();
                let mut end = offset;
                let mut found = None;
                let mut depth = 1usize;
                let mut inner_fence = None;
                for next in lookahead.by_ref() {
                    end += next.len();
                    let trimmed = next.trim_start();
                    if let Some(marker) = trimmed
                        .get(..3)
                        .filter(|prefix| *prefix == "```" || *prefix == "~~~")
                    {
                        if inner_fence.is_none() {
                            inner_fence = Some(marker);
                        } else if inner_fence == Some(marker) {
                            inner_fence = None;
                        }
                        continue;
                    }
                    if inner_fence.is_some() {
                        continue;
                    }
                    if opening_tag(trimmed).is_some_and(|opening| opening.eq_ignore_ascii_case(tag))
                        && !closes_inline(trimmed, tag)
                    {
                        depth += 1;
                    }
                    if closing_tag(next.trim())
                        .is_some_and(|closing| closing.eq_ignore_ascii_case(tag))
                    {
                        depth -= 1;
                        if depth == 0 {
                            found = Some(end);
                            break;
                        }
                    }
                }
                if found.is_some() {
                    lines = lookahead;
                } else {
                    // Do not reinterpret nested text inside an unclosed wrapper.
                    break;
                }
                found
            }
        } else {
            None
        };
        if let Some(end) = end {
            let output = output.get_or_insert_with(|| String::with_capacity(text.len()));
            output.push_str(&text[kept..start]);
            if !header {
                output.push('\n');
            }
            kept = end;
            offset = end;
        }
    }
    match output {
        Some(mut output) => {
            output.push_str(&text[kept..]);
            Cow::Owned(output)
        }
        None => Cow::Borrowed(text),
    }
}

fn opening_tag(line: &str) -> Option<&str> {
    let inner = line.strip_prefix('<')?.split_once('>')?.0;
    let tag = inner.split_ascii_whitespace().next()?;
    [
        "environment_context",
        "instructions",
        "user_instructions",
        "developer_instructions",
        "skill",
        "system-reminder",
        "environment_details",
    ]
    .into_iter()
    .any(|known| tag.eq_ignore_ascii_case(known))
    .then_some(tag)
}

fn closing_tag(line: &str) -> Option<&str> {
    line.strip_prefix("</")?.strip_suffix('>')
}

fn closes_inline(line: &str, tag: &str) -> bool {
    let line = line.trim_end();
    line.get(line.len().saturating_sub(tag.len() + 3)..)
        .and_then(closing_tag)
        .is_some_and(|closing| closing.eq_ignore_ascii_case(tag))
}

pub(super) fn useful_title(title: &str) -> bool {
    let title = title.trim();
    !title.is_empty()
        && !title.starts_with('<')
        && !title
            .get(..AGENT_HEADER.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(AGENT_HEADER))
        && !title.eq_ignore_ascii_case("Complete assignment thoroughly:")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_containers_and_fenced_closing_tags_do_not_leak_wrapper_tails() {
        let source = "<skill>\n<skill>\ninner policy\n</skill>\n```xml\n</skill>\n```\nouter policy\n</skill>\nFind the saved session";
        assert_eq!(clean(source), "\nFind the saved session");
        let incomplete = "<skill>\n<skill>\ninner\n</skill>\nunfinished";
        assert_eq!(clean(incomplete), incomplete);
    }

    #[test]
    fn strips_balanced_harness_blocks_but_keeps_requests_on_both_sides() {
        let source = "Find the crash\n<environment_context>\nsecret workspace\n</environment_context>\nFix startup\n<skill name=\"debug\">\n```sh\nmetadata\n```\n</skill>\nKeep the backtrace";
        assert_eq!(
            clean(source),
            "Find the crash\n\nFix startup\n\nKeep the backtrace"
        );
    }

    #[test]
    fn preserves_literal_xml_in_code_and_unclosed_or_unknown_blocks() {
        let source = "```xml\n<skill>\nliteral example\n</skill>\n```\n<invoice>\nreal input\n</invoice>\n<environment_context>\nunfinished user text";
        assert_eq!(clean(source), source);
    }

    #[test]
    fn ordinary_instruction_words_and_inline_markup_are_not_harness_blocks() {
        let source =
            "Explain these instructions.\nUse <skill> literally.\nReview AGENTS.md parsing.\n";
        assert_eq!(clean(source), source);
        assert!(useful_title("Improve skill parsing"));
        assert!(!useful_title("<environment_context>"));
        assert!(!useful_title("Complete assignment thoroughly:"));
    }

    #[test]
    fn agent_header_and_case_insensitive_containers_do_not_replace_task_content() {
        assert_eq!(
            clean(
                "# AGENTS.md instructions for /work\n<INSTRUCTIONS>\npolicy\n</INSTRUCTIONS>\nBuild a search tool"
            ),
            "\nBuild a search tool"
        );
        assert_eq!(
            clean("<skill>policy</skill>\nFind my notes"),
            "\nFind my notes"
        );
    }
}
