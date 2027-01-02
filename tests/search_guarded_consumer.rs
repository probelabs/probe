//! Trace a named local helper back to a guarded use in an anonymous method.
use std::{fs, process::Command};

const KITCHEN: &str = r#"function Kitchen() {}

Kitchen.prototype.needsCooling = function needsCooling(dish) {
  return dish.temperature < 5;
};

Kitchen.prototype.dispatch = function (order) {
  const boxes = [];
  // instructions
  function packDish(dish, container) {
    boxes.push({ dish, container });
  }

  // orders
  return boxes;
};
"#;

const DELIVERY: &str = r#"if (order.delivery) {
    const dish = order.main;
    const keepCold = this.needsCooling(dish);
    if (keepCold && !order.hasIce) {
      throw new Error("Missing ice");
    }
    if (keepCold) {
      packDish(dish, "insulated");
    } else {
      packDish(dish, "standard");
    }
  }"#;

const PICKUP: &str = r#"if (order.pickup) {
    const dish = order.main;
    const keepCold = this.needsCooling(dish);
    if (keepCold) {
      packDish(dish, "pickup");
    }
  }"#;

fn outline(orders: &str) -> String {
    // Keep the enclosing method above the whole-body completion threshold.
    let source = KITCHEN
        .replace(
            "  // instructions",
            &"  // packing instructions\n".repeat(48),
        )
        .replace("// orders", orders);
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("main.js"), &source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            "needsCooling packDish keepCold",
            ".",
            "--session",
            "first",
            "--max-tokens",
            "5000",
            "--format",
            "outline",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let page = String::from_utf8(output.stdout).unwrap();
    assert!(page.contains("return dish.temperature < 5;"), "{page}");
    assert_eq!(
        page.matches("boxes.push({ dish, container });").count(),
        1,
        "{page}"
    );
    assert!(!page.contains("// packing instructions"), "{page}");
    page
}

#[test]
fn stronger_guard_includes_the_enclosing_method_and_both_outcomes() {
    for orders in [
        format!("{PICKUP}\n  {DELIVERY}"),
        format!("{DELIVERY}\n  {PICKUP}"),
        format!("{DELIVERY} else {PICKUP}"),
    ] {
        let page = outline(&orders);
        for line in [
            "Kitchen.prototype.dispatch = function (order) {",
            "if (order.delivery) {",
            "const dish = order.main;",
            "const keepCold = this.needsCooling(dish);",
            "if (keepCold && !order.hasIce) {",
            "throw new Error(\"Missing ice\");",
            "if (keepCold) {",
            "packDish(dish, \"insulated\");",
            "packDish(dish, \"standard\");",
        ] {
            assert_eq!(page.matches(line).count(), 1, "{line} in {page}");
        }
        assert!(!page.contains("order.pickup"), "{page}");
    }
}

fn assert_no_branch(orders: &str) {
    let page = outline(orders);
    assert!(!page.contains("Kitchen.prototype.dispatch"), "{page}");
    assert!(!page.contains("this.needsCooling(dish)"), "{page}");
    assert!(!page.contains("packDish(dish, \""), "{page}");
}

#[test]
fn equally_supported_guards_do_not_select_an_arbitrary_order() {
    let other = PICKUP.replace("pickup", "courier");
    assert_no_branch(&format!("{PICKUP}\n  {other}"));
}

#[test]
fn callback_calls_and_nested_tests_do_not_supply_production_evidence() {
    assert_no_branch(&format!("order.onReady(() => {{\n  {DELIVERY}\n  }});"));
    assert_no_branch(&DELIVERY.replace(
        "packDish(dish, \"insulated\");",
        "expect(dish).toBeFresh();\n      packDish(dish, \"insulated\");",
    ));
    let delayed = DELIVERY
        .replace("packDish(dish,", "order.onReady(() => packDish(dish,")
        .replace("\"insulated\");", "\"insulated\"));")
        .replace("\"standard\");", "\"standard\"));");
    assert_no_branch(&delayed);
}

#[test]
fn the_guard_must_read_the_original_local_result() {
    assert_no_branch(&DELIVERY.replace("this.needsCooling", "other.needsCooling"));
    assert_no_branch(&DELIVERY.replace(
        "throw new Error(\"Missing ice\");",
        "order.missingIce = true;",
    ));
    assert_no_branch(&DELIVERY.replace("if (keepCold) {", "if (order.keepCold) {"));
    assert_no_branch(&DELIVERY.replace("const keepCold", "let keepCold").replace(
        "if (keepCold) {",
        "keepCold = order.override;\n    if (keepCold) {",
    ));
}

#[test]
fn a_block_local_packer_can_shadow_the_displayed_helper() {
    for binding in [
        "const packDish = order.pack;",
        "const { packDish } = order;",
        "const { pack: packDish } = order;",
    ] {
        assert_no_branch(&DELIVERY.replace(
            "const dish = order.main;",
            &format!("const dish = order.main;\n    {binding}"),
        ));
    }
}

#[test]
fn a_single_line_else_if_cannot_end_before_its_own_header() {
    let orders = r#"if (order.cancelled) {
    return [];
  } else if (order.delivery) { const keepCold = this.needsCooling(order.main); if (keepCold) packDish(order.main, "insulated"); }"#;
    // A legal single-line branch may be left out, but must not crash the search.
    outline(orders);
}
