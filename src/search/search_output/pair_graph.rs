//! Rank local dependencies of visible named operations. Candidate declarations
//! must be unambiguous within their own receiver, even with several owners.
use super::*;

// A single allowance across both directions and both hops. The
// renderer separately enforces its token, byte and page limits.
const ROWS: usize = 40;

// Go puts all methods in file scope. A method on an unrelated
// receiver is not another implementation on the selected receiver.
fn unique(target: Node, name: &str, src: &OutlineSource) -> bool {
    if target.child_by_field_name("receiver").is_none() {
        return invocation::unique(target, name, src.text);
    }
    let Some(scope) = target.parent() else {
        return false;
    };
    let mut cursor = scope.walk();
    let collision = scope.named_children(&mut cursor).any(|other| {
        other != target
            && function_name(other).is_some_and(|n| text(n, src.text) == name)
            && continuity::same_scope(other, target, src)
    });
    !collision
}

// A trait implementation and an inherent implementation can live in
// different blocks. Only accept the same local type and generic spelling.
// The excerpts show related declarations, not a runtime dispatch claim.
fn same_type(a: Node, b: Node, code: &str) -> Option<bool> {
    let a = a.parent()?.parent()?;
    let b = b.parent()?.parent()?;
    if a.kind() != "impl_item" || b.kind() != "impl_item" || a.parent() != b.parent() {
        return None;
    }
    let ty = a.child_by_field_name("type")?;
    let base = ty.child_by_field_name("type").unwrap_or(ty);
    if base.kind() != "type_identifier" {
        return None;
    }
    Some(["type", "type_parameters"].iter().all(|&key| {
        a.child_by_field_name(key).map(|n| text(n, code))
            == b.child_by_field_name(key).map(|n| text(n, code))
    }))
}

fn local(caller: Node, target: Node, member: bool, src: &OutlineSource) -> bool {
    invocation::same_owner(target, caller, member, src) == Some(true)
        || member
            && target
                .parent()
                .and_then(|n| n.parent())
                .is_some_and(|imp| imp.child_by_field_name("trait").is_none())
            && same_type(caller, target, src.text) == Some(true)
}

// Only direct calls on displayed lines can give a candidate weight.
// An inner call in an argument list supplies data to the outer call.
type Key<'s> = (&'s str, bool);
fn links<'s>(
    f: Node,
    code: &'s str,
    zero: &HashSet<usize>,
) -> (HashSet<Key<'s>>, Vec<(Key<'s>, Key<'s>)>) {
    let mut calls = Vec::new();
    let (_, sites) = support::references_with_sites(f, code, Some(zero), |key, n| {
        let Some(call) = n
            .parent()
            .and_then(|p| if key.1 { p.parent() } else { Some(p) })
        else {
            return;
        };
        if !matches!(call.kind(), "call_expression" | "call")
            || call.has_error()
            || calls.len() >= 64
        {
            return;
        }
        let (a, b) = range(call);
        if !(a..=b).all(|i| zero.contains(&(i - 1)))
            || std::iter::successors(call.parent(), |n| n.parent())
                .take_while(|&n| n != f)
                .any(|n| continuity::callable(n.kind()))
        {
            return;
        }
        calls.push((
            key,
            std::iter::successors(call.parent(), |n| n.parent())
                .take_while(|&n| n != f)
                .find(|n| matches!(n.kind(), "call_expression" | "call"))
                .map(|n| n.start_byte()),
            call.byte_range(),
            call.child_by_field_name("arguments")
                .map(|n| n.byte_range()),
        ));
    });
    calls.retain(|(k, _, _, _)| sites.contains_key(k));
    let mut edges = Vec::new();
    for (outer, _, parent, args) in &calls {
        for (inner, enclosing, site, _) in &calls {
            if inner != outer
                && *enclosing == Some(parent.start)
                && args
                    .as_ref()
                    .is_some_and(|r| r.contains(&site.start) && site.end <= r.end)
            {
                edges.push((*outer, *inner));
            }
        }
    }
    (calls.into_iter().map(|x| x.0).collect(), edges)
}

// A reverse edge is useful when a resource is released by calling a
// requested operation, or when a visible return type ties the two
// requested methods to a Drop implementation already on this page.
fn destructor<'t>(
    f: Node<'t>,
    seeds: &[Vec<Node>; 2],
    src: &OutlineSource,
    shown: &HashSet<usize>,
) -> Option<Node<'t>> {
    let imp = f.parent()?.parent()?;
    let code = src.text;
    let (a, b) = range(imp);
    if imp.kind() != "impl_item"
        || !matches!(
            text(imp.child_by_field_name("trait")?, code),
            "Drop" | "std::ops::Drop" | "core::ops::Drop"
        )
        || b - a > 12
        || !isolated(imp, code)
    {
        return None;
    }
    let ty = imp.child_by_field_name("type")?;
    let sites = support::references_with_sites(f, code, None, |_, _| {}).1;
    for i in 0..2 {
        for &op in &seeds[i] {
            if same_type(f, op, code) != Some(true) {
                continue;
            }
            let method = text(function_name(op)?, code);
            for &other in &seeds[1 - i] {
                if continuity::same_scope(op, other, src) && sites.contains_key(&(method, true)) {
                    return Some(imp);
                }
                if !shown.contains(&a)
                    || ty.kind() != "type_identifier"
                    || other
                        .parent()
                        .and_then(|n| n.parent())
                        .and_then(|n| n.parent())
                        != imp.parent()
                {
                    continue;
                }
                if let Some(ret) = other.child_by_field_name("return_type") {
                    let mut stack = vec![ret];
                    while let Some(n) = stack.pop() {
                        if n.kind() == "type_identifier"
                            && text(n, code) == text(ty, code)
                            && shown.contains(&range(n).0)
                        {
                            return Some(imp);
                        }
                        stack.extend(n.named_children(&mut n.walk()));
                    }
                }
            }
        }
    }
    None
}

// Taking the address of a receiver field gives a local operation
// access to the same mutable storage. This does not establish a write.
fn borrowed<'s>(f: Node, code: &'s str) -> HashSet<&'s str> {
    let mut fields = HashSet::new();
    let Some(owner) = support::receiver_binding(f, code) else {
        return fields;
    };
    let mut stack = vec![f];
    while let Some(n) = stack.pop() {
        if n != f && continuity::callable(n.kind()) {
            continue;
        }
        if n.kind() == "unary_expression"
            && n.child_by_field_name("operator")
                .is_some_and(|o| text(o, code) == "&")
        {
            if let Some(name) = n
                .child_by_field_name("operand")
                .and_then(|v| dependencies::field(v, owner, code))
            {
                fields.insert(name);
            }
        }
        stack.extend(n.named_children(&mut n.walk()));
    }
    fields
}

pub(super) fn rank(
    names: &[String; 2],
    file: &str,
    src: &OutlineSource,
    anchors: &HashSet<usize>,
    emitted: &HashSet<usize>,
) -> Option<Fill> {
    let tree = src.tree.as_ref()?;
    let root = tree.root_node();
    let lang = src.language.as_deref()?;
    if root.has_error()
        || root.descendant_count() > 40000
        || crate::language::is_test_file(Path::new(file))
        || !definitions::safe_target(Path::new(file))
    {
        return None;
    }
    let clean = |f: Node| definitions::test_free(tree, src.text, lang, range(f));
    let mut seeds: [Vec<Node>; 2] = Default::default();
    let mut pool = Vec::new();
    let mut pending = vec![root];
    while let Some(n) = pending.pop() {
        if !continuity::callable(n.kind()) {
            pending.extend(n.named_children(&mut n.walk()));
            continue;
        }
        let Some(id) = function_name(n) else {
            continue;
        };
        let name = text(id, src.text);
        if let Some(i) = names.iter().position(|k| k == name) {
            if anchors.contains(&range(id).0) && n.child_by_field_name("body").is_some() {
                seeds[i].push(n);
                if seeds[i].len() > 6 {
                    return None;
                }
            }
        } else if range(n).1 - range(n).0 < ROWS && n.child_by_field_name("body").is_some() {
            if pool.len() >= 256 {
                return None;
            }
            pool.push((name, n));
        }
    }
    let zero: HashSet<_> = anchors.iter().filter_map(|i| i.checked_sub(1)).collect();
    if seeds.iter().any(Vec::is_empty) || seeds.iter().flatten().any(|&n| !clean(n)) {
        return None;
    }
    let mut best = None;
    let mut drop_range = None;
    for &(name, n) in &pool {
        if name != "drop" || !clean(n) {
            continue;
        }
        if let Some(imp) = destructor(n, &seeds, src, anchors) {
            let (a, b) = range(imp);
            if !clean(imp) || (range(n).0..=range(n).1).any(|i| emitted.contains(&i)) {
                continue;
            }
            if drop_range.replace((a, b)).is_some() {
                return None;
            }
        }
    }
    let available = |name: &str, n: Node| {
        let (a, b) = range(n);
        (a..=b).all(|i| !emitted.contains(&i))
            && isolated(n, src.text)
            && unique(n, name, src)
            && clean(n)
    };
    let mut omit = emitted.clone();
    let mut stack: Vec<_> = pool.iter().map(|&(_, n)| n).collect();
    while let Some(n) = stack.pop() {
        if is_comment_node(&n) && isolated(n, src.text) {
            let (a, b) = range(n);
            omit.extend(a..=b);
        } else {
            stack.extend(n.named_children(&mut n.walk()));
        }
    }
    let cost = |(a, b): (usize, usize)| {
        (a..=b)
            .filter(|i| !omit.contains(i) && !src.lines[i - 1].trim().is_empty())
            .count()
    };
    let mut field_cache = std::collections::HashMap::new();
    for &a in &seeds[0] {
        for &b in &seeds[1] {
            if !continuity::same_scope(a, b, src)
                || seeds.iter().any(|group| {
                    group
                        .iter()
                        .filter(|&&n| continuity::same_scope(n, a, src))
                        .count()
                        != 1
                })
            {
                continue;
            }
            let ops = [a, b];
            let [left, right] = ops.map(|f| links(f, src.text, &zero));
            let mut common = Vec::new();
            let mut resolved = std::collections::HashMap::new();
            for &(name, target) in &pool {
                let (lo, hi) = range(target);
                if (lo..=hi).any(|i| emitted.contains(&i)) {
                    continue;
                }
                for key in [(name, true), (name, false)] {
                    let from = [&left.0, &right.0]
                        .into_iter()
                        .enumerate()
                        .filter(|(i, set)| set.contains(&key) && local(ops[*i], target, key.1, src))
                        .count();
                    if from == 0 || !available(name, target) {
                        continue;
                    }
                    if from == 2 {
                        common.push(target);
                    }
                    if resolved.insert(key, target).is_some() || resolved.len() > 8 {
                        return None;
                    }
                }
            }
            let mut selected = common.clone();
            for (outer, inner) in left.1.into_iter().chain(right.1) {
                if let (Some(&x), Some(&y)) = (resolved.get(&outer), resolved.get(&inner)) {
                    selected.extend([x, y]);
                }
            }
            selected.sort_unstable_by_key(|n| n.start_byte());
            selected.dedup();
            if selected.is_empty() {
                continue;
            }
            let mut add: Vec<_> = selected.iter().copied().map(range).collect();
            let mut left = ROWS.checked_sub(add.iter().copied().map(cost).sum::<usize>())?;
            let mut extra = Vec::new();
            // A short direct input can explain how the shared operation
            // is used. Give it priority over unconnected siblings.
            if !common.is_empty() {
                for &node in resolved.values() {
                    let (a, b) = range(node);
                    if b - a <= 3 && !add.contains(&(a, b)) {
                        extra.push((cost((a, b)), a, b));
                    }
                }
            }
            // Take at most one more hop from shared calls.
            for node in common {
                let sites = support::references_with_sites(node, src.text, None, |_, _| {}).1;
                for &(name, target) in &pool {
                    let (lo, hi) = range(target);
                    if hi - lo > 5
                        || add.contains(&(lo, hi))
                        || (lo..=hi).any(|i| emitted.contains(&i))
                    {
                        continue;
                    }
                    if [true, false].iter().any(|&member| {
                        sites.contains_key(&(name, member)) && local(node, target, member, src)
                    }) && available(name, target)
                    {
                        extra.push((cost((lo, hi)), lo, hi));
                    }
                }
            }
            for node in selected {
                let fields = borrowed(node, src.text);
                if fields.is_empty() {
                    continue;
                }
                let mut connected = pool.iter().filter(|(_, n)| {
                    range(*n).1 - range(*n).0 <= 4
                        && continuity::same_scope(*n, node, src)
                        && !add.contains(&range(*n))
                        && !fields.is_disjoint(
                            field_cache
                                .entry(n.id())
                                .or_insert_with(|| borrowed(*n, src.text)),
                        )
                });
                if let Some(&(name, target)) = connected.next() {
                    let (lo, hi) = range(target);
                    if connected.next().is_none() && available(name, target) {
                        extra.push((cost((lo, hi)), lo, hi));
                    }
                }
            }
            extra.sort_unstable();
            extra.dedup();
            for (cost, lo, hi) in extra {
                if left >= cost {
                    left -= cost;
                    add.push((lo, hi));
                }
            }
            if !add.is_empty() && best.replace(add).is_some() {
                return None;
            }
        }
    }
    let mut add = best.unwrap_or_default();
    if let Some(span) = drop_range {
        if add.iter().copied().map(cost).sum::<usize>() + cost(span) <= ROWS {
            add.push(span);
        }
    }
    materialize(src, file, omit, add)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(path: &str, code: &str, anchors: &[usize]) -> String {
        let src = OutlineSource::new(path, code);
        let visible = anchors.iter().copied().collect();
        rank(
            &["open".into(), "close".into()],
            path,
            &src,
            &visible,
            &visible,
        )
        .map(|f| {
            f.rows
                .into_iter()
                .map(|r| r.text)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
    }

    #[test]
    fn use_the_second_visible_call_but_never_a_hidden_or_shadowed_one() {
        let s = "def read(): return 7
def scale(x): return x * 5
def open():
    read()
    return scale(read())
def close(): pass";
        let rows = output("codec.py", s, &[3, 4, 5, 6]);
        assert!(
            rows.contains("return 7") && rows.contains("x * 5"),
            "{rows}"
        );
        assert!(output("codec.py", s, &[3, 4, 6]).is_empty());
        assert!(output(
            "codec.py",
            &s.replace("open()", "open(read)"),
            &[3, 4, 5, 6]
        )
        .is_empty());
        assert!(output(
            "codec.py",
            &s.replace("scale(read())", "scale(list(read()))"),
            &[3, 4, 5, 6]
        )
        .is_empty());
    }

    #[test]
    fn compare_exact_owners_and_avoid_reporting_a_caller_as_the_helper() {
        let code = "struct Channel<T>(T);
impl<T> Channel<T> {
    fn drain(&self){ self.ready(); }
    fn ready(&self){}
}
impl<T> Gate for Channel<T> {
    fn open(&self){self.drain();}
    fn close(&self){self.drain();}
}
impl<T> Drop for Channel<T> {
    fn drop(&mut self){self.close();}
}";
        let shown = [7, 8];
        let rows = output("stream.rs", code, &shown);
        for text in ["fn drain", "fn ready", "impl<T> Drop", "fn drop"] {
            assert!(rows.contains(text), "{text}: {rows}");
        }
        assert!(!rows.contains("fn open"));
        let mismatch = code.replacen("impl<T> Channel<T>", "impl<T> Other<T>", 1);
        assert!(!output("stream.rs", &mismatch, &shown).contains("drain"));
        assert!(output("stream.rs", code, &[7]).is_empty());
        assert!(output("stream.rs", code, &[7, 8, 3]).contains("fn drop"));
        assert!(!output("stream.rs", code, &[7, 8, 3]).contains("fn drain"));
    }

    #[test]
    fn follow_only_the_connected_receiver_and_unique_shared_storage() {
        let code = "package app
func (b *Bucket) open(){ b.put(b.read()) }
func (b *Bucket) close(){}
func (b *Bucket) put(n int){ b.total=n }
func (b *Bucket) read() int { return load(&b.pending) }
func (b *Bucket) add(n int){ inc(&b.pending, n) }
func (x *Idle) add(n int){ panic(n) }
func (x *Idle) open(){}
func (x *Idle) close(){}
";
        let shown = [2, 3, 8, 9];
        let rows = output("storage.go", code, &shown);
        assert!(
            rows.contains("load(") && rows.contains("inc(") && !rows.contains("panic"),
            "{rows}"
        );
        let ambiguous = format!("{code}func (b *Bucket) clear(){{ zero(&b.pending) }}");
        let rows = output("storage.go", &ambiguous, &shown);
        assert!(!rows.contains("inc(") && !rows.contains("zero("));
        let shadowed = code.replace("b.put(b.read())", "b.put(x.read())");
        assert!(output("storage.go", &shadowed, &shown).is_empty());
    }
}
