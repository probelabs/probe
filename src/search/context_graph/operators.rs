//! Ruby operators have no identifier for the lexical graph to match.
//! Associate syntax sites with methods in the very same class or module body.
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::Node;

type Key = (usize, String);

#[derive(Default)]
pub(super) struct Facts {
    definitions: BTreeMap<Key, Option<usize>>,
    calls: Vec<(usize, usize, Key)>,
    ambiguous: bool,
    dynamic_names: bool,
    replaced: BTreeSet<Key>,
}

fn owner(method: Node) -> Option<usize> {
    let body = method.parent()?;
    let class = body.parent()?;
    (body.kind() == "body_statement" && matches!(class.kind(), "class" | "module"))
        .then(|| class.start_byte())
}

fn site<'s>(n: Node, source: &'s str, opening: bool) -> Option<(usize, usize, &'s str)> {
    let receiver = match n.kind() {
        "binary" => n.child_by_field_name("left")?,
        "unary" => n.child_by_field_name("operand")?,
        _ => return None,
    };
    if receiver.kind() != "self" || n.start_position().row != n.end_position().row {
        return None;
    }
    let op = n
        .child_by_field_name("operator")?
        .utf8_text(source.as_bytes())
        .ok()?;
    let op = match (n.kind(), op) {
        ("unary", "-") => "-@",
        ("unary", "+") => "+@",
        (_, "and" | "or" | "&&" | "||" | "defined?" | "not") => return None,
        _ => op,
    };
    let mut block_allowed = !opening;
    for parent in std::iter::successors(n.parent(), |p| p.parent()).take(32) {
        match parent.kind() {
            "method" => return Some((parent.start_position().row, owner(parent)?, op)),
            // A custom iterator may rebind self. Only explicit related
            // reads accept one ordinary enumeration block as a possible link.
            "block" | "do_block" => {
                let call = parent.parent()?;
                if !block_allowed
                    || call.kind() != "call"
                    || call.child_by_field_name("block") != Some(parent)
                    || call.child_by_field_name("receiver").is_none()
                    || call
                        .child_by_field_name("operator")?
                        .utf8_text(source.as_bytes())
                        != Ok(".")
                    || call.child_by_field_name("arguments").is_some()
                    || call
                        .child_by_field_name("method")?
                        .utf8_text(source.as_bytes())
                        != Ok("each")
                {
                    return None;
                }
                block_allowed = false;
            }
            "singleton_method" | "singleton_class" | "class" | "module" | "lambda" => return None,
            _ => {}
        }
    }
    None
}

impl Facts {
    pub(super) fn visit(&mut self, n: Node, source: &str, opening: bool) {
        if self.ambiguous {
            return;
        }
        match n.kind() {
            "call" => {
                if n.child_by_field_name("method").is_some_and(|id| {
                    matches!(
                        id.utf8_text(source.as_bytes()),
                        Ok("alias_method" | "define_method" | "remove_method" | "undef_method")
                    )
                }) {
                    self.dynamic_names = true;
                    self.ambiguous = n.child_by_field_name("arguments").is_some_and(|args| {
                        (0..args.named_child_count()).any(|i| {
                            args.named_child(i)
                                .is_some_and(|arg| operator_name(arg, source))
                        })
                    });
                }
            }
            "alias" | "undef" => {
                // Literal aliases and undef only invalidate the names
                // they modify. The other methods keep their call evidence.
                let count = if n.kind() == "alias" {
                    1
                } else {
                    n.named_child_count()
                };
                for i in 0..count {
                    let Some(name) = n.named_child(i) else {
                        continue;
                    };
                    if operator_name(name, source) {
                        self.ambiguous = true;
                    } else if let Some(class) =
                        owner(n).filter(|_| matches!(name.kind(), "identifier" | "simple_symbol"))
                    {
                        let word = source[name.byte_range()].trim_start_matches(':');
                        self.replaced.insert((class, word.to_owned()));
                    } else {
                        self.dynamic_names = true;
                    }
                }
            }
            "identifier" if !opening => {
                // A standalone bare expression can invoke a zero-argument
                // method. Reject possible locals and parameters conservatively.
                let Some(body) = n.parent().filter(|b| b.kind() == "body_statement") else {
                    return;
                };
                let Some(method) = body.parent().filter(|m| m.kind() == "method") else {
                    return;
                };
                let Some(class) = owner(method) else {
                    return;
                };
                let word = &source[n.byte_range()];
                let prefix = &source[method.start_byte()..n.start_byte()];
                if prefix.len() <= 8192 && !prefix.contains(word) {
                    self.calls.push((
                        method.start_position().row,
                        n.start_position().row,
                        (class, word.to_owned()),
                    ));
                }
            }
            "method" => {
                let Some(name) = n.child_by_field_name("name").filter(|id| {
                    id.kind() == "operator"
                        || (!opening && id.kind() == "identifier" && owner(n).is_some())
                }) else {
                    return;
                };
                if let (Some(class), Ok(op)) = (owner(n), name.utf8_text(source.as_bytes())) {
                    self.definitions
                        .entry((class, op.to_owned()))
                        .and_modify(|value| *value = None)
                        .or_insert_with(|| {
                            (name.kind() == "operator"
                                || n.child_by_field_name("parameters").is_none())
                            .then_some(n.start_position().row)
                        });
                } else {
                    self.ambiguous = true;
                }
            }
            "binary" | "unary" => {
                if let Some((caller, class, op)) = site(n, source, opening) {
                    self.calls
                        .push((caller, n.start_position().row, (class, op.to_owned())));
                }
            }
            _ => {}
        }
    }

    // Zero-based (caller declaration, expression, operator declaration).
    pub(super) fn edges(&self) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
        self.calls.iter().filter_map(|(caller, row, key)| {
            if self.ambiguous
                || self.replaced.contains(key)
                || (self.dynamic_names && key.1.chars().any(|c| c.is_alphanumeric() || c == '_'))
            {
                return None;
            }
            Some((*caller, *row, (*self.definitions.get(key)?)?))
        })
    }
}

// A literal replacement invalidates the static association. Dynamic method
// generation is not resolved here, just as for ordinary named calls.
fn operator_name(node: Node, source: &str) -> bool {
    if node.kind() == "operator" {
        return true;
    }
    matches!(node.kind(), "simple_symbol" | "delimited_symbol" | "string")
        && node.utf8_text(source.as_bytes()).is_ok_and(|s| {
            let name = s.trim_start_matches(':').trim_matches(['\'', '"']);
            !name.is_empty()
                && name
                    .chars()
                    .all(|ch| ch.is_ascii_punctuation() && ch != '_')
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bare_call_excludes_parameters_locals_and_other_owners() {
        for (args, pre, target, expected) in [
            ("", "", "def confirm", 1),
            ("", "", "alias unrelated other\ndef confirm", 1),
            ("", "", "alias unrelated +\ndef confirm", 1),
            (
                "",
                "",
                "def confirm\nend\nend\nclass Other\nalias confirm check\ndef other",
                1,
            ),
            ("(confirm)", "", "def confirm", 0),
            ("", "confirm = true", "def confirm", 0),
            ("", "", "def confirm(arg)", 0),
            ("", "", "alias_method :confirm, :check\ndef confirm", 0),
            (
                "",
                "",
                "def confirm\nend\nalias confirm check\ndef other",
                0,
            ),
            ("", "", "end\nclass Other\ndef confirm", 0),
        ] {
            let text =
                format!("class Ledger\ndef commit{args}\n{pre}\nconfirm\nend\n{target}\nend\nend");
            let tree = crate::language::get_or_parse_tree_pooled("ledger.rb", &text, "rb").unwrap();
            let mut stack = vec![tree.root_node()];
            let mut facts = Facts::default();
            while let Some(n) = stack.pop() {
                facts.visit(n, &text, false);
                stack.extend(n.named_children(&mut n.walk()));
            }
            assert_eq!(facts.edges().count(), expected, "{text}");
        }
    }
}
