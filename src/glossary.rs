use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::Path,
    sync::OnceLock,
};

use anyhow::{Context, Result, bail};
use regex::Regex;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Default)]
pub struct Glossary {
    pub pairs: Vec<(String, String)>,
    tokens: Vec<String>,
    token_pattern: Option<Regex>,
    indices: HashMap<String, usize>,
    source_pattern: Option<Regex>,
}

impl Glossary {
    pub fn load(path: &Path, inline: &HashMap<String, String>) -> Result<Self> {
        let mut values = HashMap::new();
        if !path.as_os_str().is_empty() {
            let content = fs::read_to_string(path)
                .with_context(|| format!("术语表文件不存在: {}", path.display()))?;
            let content = content.trim_start_matches('\u{feff}').trim();
            let groups = Regex::new(r"\r?\n\s*\r?\n")?;
            for group in groups.split(content) {
                let mut lines = group.lines();
                let source = lines.next().unwrap_or("").trim();
                let target = lines.next().unwrap_or(source).trim();
                if !source.is_empty() {
                    values.insert(source.to_owned(), target.to_owned());
                }
            }
        }
        values.extend(inline.iter().filter_map(|(source, target)| {
            let source = source.trim();
            (!source.is_empty()).then(|| (source.to_owned(), target.trim().to_owned()))
        }));
        let mut pairs = values.into_iter().collect::<Vec<_>>();
        pairs.sort_by(|a, b| {
            b.0.chars()
                .count()
                .cmp(&a.0.chars().count())
                .then_with(|| a.0.cmp(&b.0))
        });
        let json = serde_json::to_vec(&pairs)?;
        let digest = format!("{:x}", Sha256::digest(json));
        let digest_prefix = &digest[..12];
        let tokens = pairs
            .iter()
            .enumerate()
            .map(|(i, _)| format!("{{{{etg_{digest_prefix}_{i:06}}}}}"))
            .collect::<Vec<_>>();
        let token_pattern = (!pairs.is_empty())
            .then(|| {
                Regex::new(&format!(
                    r"\{{\{{\s*etg_{digest_prefix}_([0-9]{{6,}})\s*\}}\}}"
                ))
            })
            .transpose()?;
        let indices = pairs
            .iter()
            .enumerate()
            .map(|(index, (source, _))| (source.clone(), index))
            .collect();
        let source_pattern = (!pairs.is_empty())
            .then(|| {
                Regex::new(
                    &pairs
                        .iter()
                        .map(|(source, _)| term_pattern(source))
                        .collect::<Vec<_>>()
                        .join("|"),
                )
            })
            .transpose()
            .context("术语表过大，无法编译匹配规则")?;
        Ok(Self {
            pairs,
            tokens,
            token_pattern,
            indices,
            source_pattern,
        })
    }

    pub fn apply(&self, text: &str) -> String {
        if self.source_pattern.is_none() {
            return text.into();
        }
        let mut output = String::with_capacity(text.len());
        let mut end = 0;
        for token in markup_token_pattern().find_iter(text) {
            output.push_str(&self.apply_plain(&text[end..token.start()]));
            output.push_str(token.as_str());
            end = token.end();
        }
        output.push_str(&self.apply_plain(&text[end..]));
        output
    }

    fn apply_plain(&self, text: &str) -> String {
        self.source_pattern.as_ref().map_or_else(
            || text.to_owned(),
            |pattern| {
                pattern
                    .replace_all(text, |caps: &regex::Captures| {
                        let source = caps.get(0).unwrap().as_str();
                        self.tokens[self.indices[source]].clone()
                    })
                    .into_owned()
            },
        )
    }

    pub fn restore(&self, protected: &str, translated: &str) -> Result<String> {
        if !protected.contains("{{etg_") {
            return Ok(translated.into());
        }
        let Some(token_pattern) = &self.token_pattern else {
            if translated.contains("{{etg_") {
                bail!("译文包含未知术语占位符");
            }
            return Ok(translated.into());
        };
        let mut counts = BTreeMap::<usize, (usize, usize)>::new();
        for caps in token_pattern.captures_iter(protected) {
            let full = caps.get(0).unwrap().as_str();
            let digits = caps.get(1).unwrap().as_str();
            let Ok(index) = digits.parse::<usize>() else {
                continue;
            };
            if self.tokens.get(index).is_some_and(|token| token == full) {
                counts.entry(index).or_insert((0, 0)).0 += 1;
            }
        }
        if counts.is_empty() {
            if translated.contains("{{etg_") {
                bail!("译文包含未知术语占位符");
            }
            return Ok(translated.into());
        }

        let mut output = String::with_capacity(translated.len());
        let mut last_end = 0;
        for caps in token_pattern.captures_iter(translated) {
            let full = caps.get(0).unwrap();
            let digits = caps.get(1).unwrap().as_str();
            let Ok(index) = digits.parse::<usize>() else {
                continue;
            };
            let Some((expected, actual)) = counts.get_mut(&index) else {
                continue;
            };
            if token_digits(&self.tokens[index]) != digits {
                continue;
            }
            *actual += 1;
            // Never expand more target text than the source requested. Keep counting
            // for deterministic lowest-index diagnostics below.
            if *actual > *expected {
                continue;
            }
            output.push_str(&translated[last_end..full.start()]);
            output.push_str(&self.pairs[index].1);
            last_end = full.end();
        }
        output.push_str(&translated[last_end..]);

        for (&index, &(expected, actual)) in &counts {
            if expected != actual {
                bail!("译文破坏了术语占位符: {}", self.tokens[index]);
            }
        }
        if output.contains("{{etg_") {
            bail!("译文包含未知术语占位符");
        }
        Ok(output)
    }
}

fn token_digits(token: &str) -> &str {
    token
        .strip_suffix("}}")
        .and_then(|inner| inner.rsplit_once('_'))
        .map_or("", |(_, digits)| digits)
}

fn term_pattern(source: &str) -> String {
    let mut pattern = regex::escape(source);
    if source
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
    {
        pattern.insert_str(0, r"(?-u:\b)");
    }
    if source
        .chars()
        .last()
        .is_some_and(|c| c.is_ascii_alphanumeric())
    {
        pattern.push_str(r"(?-u:\b)");
    }
    pattern
}

fn markup_token_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"\{\{etm_[ocn]_\d+\}\}").unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_terms_and_spaced_tokens_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.txt");
        fs::write(&path, "AI\n人工智能\n\nAI model\nAI模型\n").unwrap();
        let glossary = Glossary::load(&path, &HashMap::new()).unwrap();
        let protected = glossary.apply("AI model beats AI");
        assert_eq!(
            glossary.restore(&protected, &protected).unwrap(),
            "AI模型 beats 人工智能"
        );
        let spaced = protected.replace("{{", "{{ ").replace("}}", " }}");
        assert_eq!(
            glossary.restore(&protected, &spaced).unwrap(),
            "AI模型 beats 人工智能"
        );
        assert!(glossary.restore(&protected, "AI model beats").is_err());
    }

    #[test]
    fn inline_overrides_file_and_single_line_protects() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.txt");
        fs::write(&path, "OpenAI\n\nAI\nold\n").unwrap();
        let glossary = Glossary::load(
            &path,
            &[("AI".into(), "人工智能".into())].into_iter().collect(),
        )
        .unwrap();
        assert_eq!(
            glossary
                .restore(&glossary.apply("OpenAI AI"), &glossary.apply("OpenAI AI"))
                .unwrap(),
            "OpenAI 人工智能"
        );
    }

    #[test]
    fn inline_terms_are_trimmed_bounded_and_do_not_touch_markup_tokens() {
        let glossary = Glossary::load(
            Path::new(""),
            &[
                ("".into(), "bad".into()),
                ("AI".into(), "人工智能".into()),
                ("etm".into(), "bad".into()),
            ]
            .into_iter()
            .collect(),
        )
        .unwrap();
        let original = "OpenAI AI {{etm_o_100000}}text{{etm_c_100000}}";
        let protected = glossary.apply(original);
        assert!(protected.starts_with("OpenAI {{etg_"));
        assert!(protected.contains("{{etm_o_100000}}"));
        assert_eq!(
            glossary.restore(&protected, &protected).unwrap(),
            "OpenAI 人工智能 {{etm_o_100000}}text{{etm_c_100000}}"
        );
    }

    #[test]
    fn restore_handles_spaced_missing_duplicate_and_multi_error_tokens() {
        let glossary = Glossary::load(
            Path::new(""),
            &[
                ("Alpha".into(), "甲".into()),
                ("Beta".into(), "乙".into()),
                ("Gamma".into(), "丙".into()),
            ]
            .into_iter()
            .collect(),
        )
        .unwrap();
        let protected = glossary.apply("Gamma then Alpha then Beta");
        let spaced = protected.replace("{{", "{{ \t").replace("}}", "\n }}");
        assert_eq!(
            glossary.restore(&protected, &spaced).unwrap(),
            "丙 then 甲 then 乙"
        );

        // Missing token reports the lowest failing index in ascending order.
        let err = glossary
            .restore(&protected, "nothing here")
            .unwrap_err()
            .to_string();
        assert_eq!(err, format!("译文破坏了术语占位符: {}", glossary.tokens[0]));

        // Duplicate token fails with exact failing token error.
        let dup = format!("{} {}", protected, glossary.tokens[1]);
        let err = glossary.restore(&protected, &dup).unwrap_err().to_string();
        assert_eq!(err, format!("译文破坏了术语占位符: {}", glossary.tokens[1]));
    }

    #[test]
    fn restore_enforces_case_digest_digit_width_and_unexpected_tokens() {
        let glossary = Glossary::load(
            Path::new(""),
            &[
                ("Alpha".into(), "甲".into()),
                ("Beta".into(), "乙".into()),
                ("Gamma".into(), "丙".into()),
            ]
            .into_iter()
            .collect(),
        )
        .unwrap();
        let protected = glossary.apply("Alpha Gamma");
        let tok0 = &glossary.tokens[0];
        let tok1 = &glossary.tokens[1];
        let tok2 = &glossary.tokens[2];
        assert_eq!(glossary.pairs[0].0, "Alpha");
        assert_eq!(glossary.pairs[1].0, "Gamma");
        assert_eq!(glossary.pairs[2].0, "Beta");

        // Wrong case is not treated as a valid placeholder.
        let wrong_case = protected.replace("{{etg_", "{{ETG_");
        let err = glossary
            .restore(&protected, &wrong_case)
            .unwrap_err()
            .to_string();
        assert_eq!(err, format!("译文破坏了术语占位符: {tok0}"));

        // Wrong digest is left unreplaced and caught as unknown placeholder.
        let wrong_digest = format!("{protected} {{{{etg_ffffffffffff_000000}}}}");
        let err = glossary
            .restore(&protected, &wrong_digest)
            .unwrap_err()
            .to_string();
        assert_eq!(err, "译文包含未知术语占位符");

        // Extra leading zero (7 digits for index 1) is not treated as valid placeholder.
        let extra_zero_tok1 = tok1.replace("_000001}}", "_0000001}}");
        let with_extra_zero = protected.replace(tok1, &extra_zero_tok1);
        let err = glossary
            .restore(&protected, &with_extra_zero)
            .unwrap_err()
            .to_string();
        assert_eq!(err, format!("译文破坏了术语占位符: {tok1}"));

        // Extra unexpected unspaced glossary token (expected == 0) is caught.
        let extra_unspaced = format!("{protected} {tok2}");
        let err = glossary
            .restore(&protected, &extra_unspaced)
            .unwrap_err()
            .to_string();
        assert_eq!(err, "译文包含未知术语占位符");

        // Extra unexpected spaced glossary token (expected == 0) is left unreplaced.
        let spaced_tok2 = tok2.replace("{{", "{{ ").replace("}}", " }}");
        let extra_spaced = format!("{protected} {spaced_tok2}");
        assert_eq!(
            glossary.restore(&protected, &extra_spaced).unwrap(),
            format!("甲 丙 {spaced_tok2}")
        );

        // Protected containing only unknown {{etg_ token still validates translated.
        let err = glossary
            .restore("{{etg_unknown}}", "{{etg_unknown}}")
            .unwrap_err()
            .to_string();
        assert_eq!(err, "译文包含未知术语占位符");
        assert_eq!(
            glossary.restore("{{etg_unknown}}", "clean").unwrap(),
            "clean"
        );
    }

    #[test]
    fn restore_keeps_unicode_and_replacement_metacharacters_literal() {
        let glossary = Glossary::load(
            Path::new(""),
            &[("Alpha".into(), "猫$1\\尾".into())].into_iter().collect(),
        )
        .unwrap();
        let protected = glossary.apply("Alpha");
        let spaced = protected
            .replace("{{", "{{\u{2003}")
            .replace("}}", "\u{00a0}}}");
        assert_eq!(glossary.restore(&protected, &spaced).unwrap(), "猫$1\\尾");
    }

    #[test]
    fn restore_handles_large_glossary_5000_terms() {
        let inline = (0..5000usize)
            .map(|i| (format!("TermAlpha{i:04}"), format!("术语{i:04}")))
            .collect::<HashMap<_, _>>();
        let glossary = Glossary::load(Path::new(""), &inline).unwrap();
        let source = "TermAlpha0001 and TermAlpha4999";
        let protected = glossary.apply(source);
        let spaced = protected.replace("{{", "{{ ").replace("}}", " }}");
        assert_eq!(
            glossary.restore(&protected, &spaced).unwrap(),
            "术语0001 and 术语4999"
        );
    }
}
