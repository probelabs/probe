//! Resolve a Go wrapper that invokes the same operation on a field of
//! its own receiver. Require the field's declared type and a unique
//! method on that type in the admitted package.
use super::*;
use commonjs::{named, single};

fn delegate<'a>(
    focus: Node,
    src: &'a str,
    name: &str,
    rows: &HashSet<usize>,
) -> Option<(&'a str, usize)> {
    // Reuse the receiver shadow checks, including bindings on hidden rows.
    calls_receiver(focus, src, name)?;
    let receiver = text(support::receiver_binding(focus, src)?, src);
    let mut stack = vec![focus.child_by_field_name("body")?];
    let mut found = None;
    while let Some(n) = stack.pop() {
        if n.kind() == "func_literal" {
            continue;
        }
        stack.extend(named(n));
        if n.kind() != "call_expression" {
            continue;
        }
        let f = n.child_by_field_name("function")?;
        if f.kind() != "selector_expression" || text(f.child_by_field_name("field")?, src) != name {
            continue;
        }
        let field = f.child_by_field_name("operand")?;
        if field.kind() != "selector_expression"
            || text(field.child_by_field_name("operand")?, src) != receiver
            || !(f.start_position().row..=f.end_position().row).all(|i| rows.contains(&i))
        {
            continue;
        }
        let key = text(field.child_by_field_name("field")?, src);
        let line = f.end_position().row + 1;
        found = match found {
            None => Some((key, line)),
            Some((other, first)) if other == key => Some((key, line.min(first))),
            _ => return None,
        };
    }
    found
}

// Go defines a method once for the named generic type. Its type arguments
// cannot select another implementation, but a type parameter can shadow
// a package-level type with the same name.
fn parameters<'a>(spec: Node, src: &'a str) -> Vec<&'a str> {
    let mut names = Vec::new();
    if let Some(list) = spec.child_by_field_name("type_parameters") {
        for decl in named(list) {
            let mut cursor = decl.walk();
            names.extend(
                decl.children_by_field_name("name", &mut cursor)
                    .map(|n| text(n, src)),
            );
        }
    }
    names
}
fn field_type<'a>(spec: Node, src: &'a str, field: &str) -> Option<(&'a str, usize)> {
    let ty = spec.child_by_field_name("type")?;
    if spec.kind() != "type_spec" || ty.kind() != "struct_type" {
        return None;
    }
    let fields = named(ty).find(|n| n.kind() == "field_declaration_list")?;
    let entry = single(named(fields).filter(|n| {
        if n.kind() != "field_declaration" {
            return false;
        }
        if n.child_by_field_name("name").is_some() {
            return n
                .children_by_field_name("name", &mut n.walk())
                .any(|id| text(id, src) == field);
        }
        // An embedded *T has no name field and its type node is T.
        n.child_by_field_name("type")
            .is_some_and(|t| text(t, src) == field)
    }))?;
    let mut typ = entry.child_by_field_name("type")?;
    if typ.kind() == "pointer_type" {
        typ = typ.named_child(0)?;
    }
    let mut arity = 0;
    if typ.kind() == "generic_type" {
        arity = named(typ.child_by_field_name("type_arguments")?)
            .filter(|n| n.kind() == "type_elem")
            .count();
        if arity == 0 {
            return None;
        }
        typ = typ.child_by_field_name("type")?;
    }
    let name = text(typ, src);
    (typ.kind() == "type_identifier" && !parameters(spec, src).contains(&name))
        .then_some((name, arity))
}

pub(in crate::search) fn resolve(
    path: &Path,
    src: &str,
    focus: Node<'_>,
    rows: &HashSet<usize>,
    allowed: &HashSet<PathBuf>,
    allow_tests: bool,
) -> Option<SearchResult> {
    let name = text(focus.child_by_field_name("name")?, src);
    resolve_named(path, src, focus, rows, allowed, allow_tests, name)
}

pub(in crate::search) fn resolve_named(
    path: &Path,
    src: &str,
    focus: Node<'_>,
    rows: &HashSet<usize>,
    allowed: &HashSet<PathBuf>,
    allow_tests: bool,
    name: &str,
) -> Option<SearchResult> {
    if focus.kind() != "method_declaration"
        || focus.has_error()
        || !allowed.contains(path)
        || src.len() > MAX_BYTES as usize
        || !path.extension().is_some_and(|e| e == "go")
        || !allow_tests && is_test_file(path)
    {
        return None;
    }
    let caller_name = text(focus.child_by_field_name("name")?, src);
    let (field, line) = delegate(focus, src, name, rows)?;
    let lang = get_language_impl("go")?;
    let owner = lang.get_receiver_type(&focus, src.as_bytes())?;
    let package = go_package(focus.parent()?, src)?;
    let mut files = Vec::new();
    let mut scan = MAX_GO_SCAN;
    let mut parse_bytes = MAX_GO_BYTES;
    // A duplicate in another build variant makes the choice ambiguous.
    // Never draw a uniqueness conclusion from a partial sibling scan.
    for (i, p) in allowed
        .iter()
        .filter(|p| {
            p.parent() == path.parent()
                && p.extension() == path.extension()
                && (allow_tests || !is_test_file(p))
        })
        .enumerate()
    {
        if i > MAX_GO_SIBLINGS || !p.symlink_metadata().ok()?.is_file() {
            return None;
        }
        let code = scan_large_go(p, &mut scan)?;
        if p == path && code != src {
            return None;
        }
        if !has_identifier(&code, name)
            && !has_identifier(&code, caller_name)
            && !has_identifier(&code, "type")
        {
            continue;
        }
        if code.len() as u64 > MAX_BYTES {
            return None;
        }
        parse_bytes = parse_bytes.checked_sub(code.len() as u64)?;
        let tree = get_or_parse_tree_pooled(p.to_str()?, &code, "go").ok()?;
        if tree.root_node().has_error() {
            return None;
        }
        if go_package(tree.root_node(), &code)? == package {
            files.push((p, code, tree));
        }
    }
    let mut types = Vec::new();
    let mut methods = Vec::new();
    let mut callers = 0;
    for (p, code, tree) in &files {
        for n in named(tree.root_node()) {
            if n.kind() == "type_declaration" {
                for spec in named(n) {
                    if let Some(id) = spec.child_by_field_name("name") {
                        types.push((text(id, code), spec, code));
                    }
                }
            } else if n.kind() == "method_declaration" {
                let id = text(n.child_by_field_name("name")?, code);
                if id == caller_name && lang.get_receiver_type(&n, code.as_bytes())? == owner {
                    callers += 1;
                }
                if id == name {
                    methods.push((lang.get_receiver_type(&n, code.as_bytes())?, *p, n, code));
                }
            }
        }
    }
    if callers != 1 {
        return None;
    }
    let (_, spec, code) = single(types.iter().filter(|(ty, ..)| *ty == owner))?;
    let (target, arity) = field_type(*spec, code, field)?;
    let (_, declaration, target_src) = single(types.iter().filter(|(ty, ..)| *ty == target))?;
    if target == owner
        || declaration.kind() != "type_spec"
        || parameters(*declaration, target_src).len() != arity
        || matches!(
            declaration.child_by_field_name("type")?.kind(),
            "interface_type" | "pointer_type"
        )
    {
        return None;
    }
    let (_, file, method, code) = single(methods.into_iter().filter(|(ty, ..)| ty == target))?;
    let lines = range(method);
    if method.child_by_field_name("body").is_none()
        || lines.1 - lines.0 > 120
        || method.byte_range().len() > 16 * 1024
        || !crate::search::definitions::safe_target(file)
        || !crate::search::search_output::completion::isolated(method, code)
    {
        return None;
    }
    Some(SearchResult {
        file: file.to_str()?.to_owned(),
        code: text(method, code).to_owned(),
        node_type: method.kind().to_owned(),
        lines,
        context_role: Some(ContextRole::Support),
        call_site: Some(CallSite::at(path, line)),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const INNER: &str = "package queue\ntype Sink struct{}\nfunc (s *Sink) Drain() { consume() }\n";

    fn lookup(
        field: &str,
        body: &str,
        row: usize,
        target: &str,
        variant: &str,
    ) -> Option<SearchResult> {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let caller = root.join("work.go");
        let source = format!("package queue\nfunc (w *Worker) Drain() {{\n{body}\n}}\n");
        fs::write(&caller, &source).unwrap();
        let mut allowed = HashSet::from([caller.clone()]);
        for (file, code) in [
            (
                "worker.go",
                format!("package queue\ntype Worker struct {{ {field} }}\n"),
            ),
            ("sink.go", target.to_owned()),
            ("variant.go", variant.to_owned()),
        ] {
            if !code.is_empty() {
                let path = root.join(file);
                fs::write(&path, code).unwrap();
                allowed.insert(path);
            }
        }
        let tree = get_or_parse_tree_pooled(caller.to_str()?, &source, "go").ok()?;
        let focus = tree.root_node().named_child(1)?;
        resolve(
            &caller,
            &source,
            focus,
            &HashSet::from([row]),
            &allowed,
            false,
        )
    }

    #[test]
    fn follows_only_an_explicit_field_of_the_declared_receiver() {
        for (field, body) in [
            ("*Sink", "w.Sink.Drain()"),
            ("out Sink", "w.out.Drain()"),
            ("in, out *Sink", "w.out.Drain()"),
        ] {
            let hit = lookup(
                field,
                body,
                2,
                INNER,
                "package queue\nfunc (s *Else) Drain() {}\n",
            )
            .unwrap();
            assert!(hit.file.ends_with("sink.go"));
            assert_eq!(hit.lines, (3, 3));
            assert_eq!(hit.call_site.unwrap().line, 3);
            assert!(hit.code.contains("consume()"));
        }
        for (field, body) in [
            ("*Sink", "w.Drain()"),
            ("*Sink", "other.Sink.Drain()"),
            ("*Sink", "w.Sink.Flush()"),
            ("*Sink", "func() { w.Sink.Drain() }()"),
            ("*Sink", "if ok { w := other; w.Sink.Drain() }"),
            ("*Sink", "if ok { var w Other; w.Sink.Drain() }"),
            ("*Sink", "w.Sink.Drain()\nw := other"),
            ("out remote.Sink", "w.out.Drain()"),
            ("out Sink", "w.Sink.Drain()"),
            ("in, out Sink", "w.out.Drain(); w.in.Drain()"),
        ] {
            assert!(
                lookup(field, body, 2, INNER, "").is_none(),
                "{field}: {body}"
            );
        }
        assert!(lookup("*Sink", "w.Sink.Drain()", 1, INNER, "").is_none());
    }

    #[test]
    fn rejects_missing_ambiguous_or_cross_package_bindings() {
        let find =
            |target: &str, variant: &str| lookup("*Sink", "w.Sink.Drain()", 2, target, variant);
        assert!(find("", "").is_none());
        assert!(find(&INNER.replace("package queue", "package remote"), "").is_none());
        assert!(find(INNER, "package queue\nfunc (s Sink) Drain() {}\n").is_none());
        assert!(find(INNER, "package queue\ntype Worker struct { out Sink }\n").is_none());
        assert!(find(INNER, "package queue\ntype Sink struct{}\n").is_none());
        assert!(find(INNER, "package queue\nfunc (w Worker) Drain() {}\n").is_none());
    }

    #[test]
    fn never_infers_uniqueness_from_a_partial_package_scan() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let path = root.join("owner.go");
        let target = root.join("sink.go");
        let src = "package queue\ntype Worker struct { *Sink }\nfunc (w *Worker) Drain() { w.Sink.Drain() }\n";
        fs::write(&path, src).unwrap();
        fs::write(&target, INNER).unwrap();
        let tree = get_or_parse_tree_pooled(path.to_str().unwrap(), src, "go").unwrap();
        let method = tree.root_node().named_child(2).unwrap();
        let check = |files: &HashSet<PathBuf>| {
            resolve(&path, src, method, &HashSet::from([2]), files, false)
        };
        let mut files = HashSet::from([path.clone()]);
        assert!(check(&files).is_none());
        files.insert(target.clone());
        assert!(check(&files).is_some());
        #[cfg(unix)]
        {
            let link = root.join("alias.go");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            files.insert(link.clone());
            assert!(check(&files).is_none());
            files.remove(&link);
        }
        for i in 0..MAX_GO_SIBLINGS {
            let empty = root.join(format!("empty_{i}.go"));
            fs::write(&empty, "package queue\n").unwrap();
            files.insert(empty);
        }
        assert!(check(&files).is_none());
    }
}
