use std::collections::HashMap;

pub fn transform(content: &str, wiki: &str, interwiki: &HashMap<String, String>) -> String {
    let mut output = String::with_capacity(content.len());
    let mut cursor = 0;

    while cursor < content.len() {
        let rest = &content[cursor..];

        if let Some(stripped) = rest.strip_prefix("```") {
            let end = stripped
                .find("```")
                .map(|index| cursor + 3 + index + 3)
                .unwrap_or(content.len());
            output.push_str(&content[cursor..end]);
            cursor = end;
            continue;
        }

        if let Some(stripped) = rest.strip_prefix('`') {
            let end = stripped
                .find('`')
                .map(|index| cursor + 1 + index + 1)
                .unwrap_or(cursor + 1);
            output.push_str(&content[cursor..end]);
            cursor = end;
            continue;
        }

        if rest.starts_with('\\') && (rest[1..].starts_with("[[") || rest[1..].starts_with("{{")) {
            output.push_str(&rest[..3]);
            cursor += 3;
            continue;
        }

        let (opening, closing, template) = if rest.starts_with("[[") {
            ("[[", "]]", false)
        } else if rest.starts_with("{{") {
            ("{{", "}}", true)
        } else {
            let next_special = rest
                .find(|character| {
                    character == '`' || character == '\\' || character == '[' || character == '{'
                })
                .unwrap_or(rest.len());
            let end = (cursor + next_special.max(1)).min(content.len());
            output.push_str(&content[cursor..end]);
            cursor = end;
            continue;
        };

        let after_opening = cursor + opening.len();
        let Some(relative_end) = content[after_opening..].find(closing) else {
            output.push_str(&content[cursor..]);
            break;
        };
        let end = after_opening + relative_end;
        let target_and_label = &content[after_opening..end];
        let mut parts = target_and_label.splitn(2, '|');
        let raw_target = parts.next().unwrap_or_default().trim();
        let label = parts.next().unwrap_or(raw_target).trim();
        let target = if template {
            format!("Template:{raw_target}")
        } else {
            raw_target.to_owned()
        };
        let (url, label) = make_url(&target, label, wiki, interwiki);
        output.push_str(&format!("URL: [{}]({})", escape_markdown(&label), url));
        cursor = end + closing.len();
    }

    output
}

fn make_url(
    target: &str,
    label: &str,
    wiki: &str,
    interwiki: &HashMap<String, String>,
) -> (String, String) {
    let (base, page) = target
        .split_once(':')
        .and_then(|(prefix, page)| interwiki.get(prefix).map(|base| (base.as_str(), page)))
        .unwrap_or((wiki, target));
    let page = page.replace(' ', "_");
    let encoded = urlencoding::encode(&page);
    (base.replace("$1", &encoded), label.to_owned())
}

fn escape_markdown(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]")
        .replace('(', "\\(")
        .replace(')', "\\)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_links_and_templates() {
        let interwiki = HashMap::new();
        assert_eq!(
            transform(
                "[[Main Page|home]] {{Some template}}",
                "https://example.org/wiki/$1",
                &interwiki
            ),
            "URL: [home](https://example.org/wiki/Main_Page) URL: [Some template](https://example.org/wiki/Template%3ASome_template)"
        );
    }

    #[test]
    fn leaves_code_and_escaped_links_untouched() {
        let interwiki = HashMap::new();
        assert_eq!(
            transform(
                "`[[inline]]` \\[[literal]] ```[[block]]``` [[active]]",
                "https://example.org/wiki/$1",
                &interwiki
            ),
            "`[[inline]]` \\[[literal]] ```[[block]]``` URL: [active](https://example.org/wiki/active)"
        );
    }

    #[test]
    fn uses_interwiki_url_templates() {
        let interwiki = HashMap::from([(
            "w".to_owned(),
            "https://en.wikipedia.org/wiki/$1".to_owned(),
        )]);
        assert_eq!(
            transform("[[w:Main Page]]", "https://example.org/wiki/$1", &interwiki),
            "URL: [w:Main Page](https://en.wikipedia.org/wiki/Main_Page)"
        );
    }
}
