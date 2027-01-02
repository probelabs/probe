//! Keep the binding of an object whose fields are shown in a compact caller.
use std::{fs, process::Command};

const GO: &str = r#"package rates

import "errors"

func freightZones(order *Order) (string, string, error) {
    pickup := order.From.Zone
    if pickup == "" {
        pickup = order.Home.Zone
    }
    destination := order.To.Zone
    if destination == "" {
        return "", "", errors.New("missing shipping address")
    }
    if pickup == destination {
        return "", "", errors.New("local delivery only")
    }
    return pickup, destination, nil
}

func buildEstimate(order *Order) (*Estimate, error) {
    pickupZone, dropoffZone, err := freightZones(order)
    if err != nil {
        return nil, err
    }

    quote := &Estimate{
        PickupZone: pickupZone,
        AccountID: order.Account,
        DropoffZone: dropoffZone,
        // other fields
    }
    ledger := &Audit{
        Agent: order.Agent,
        Sender: order.Account,
    }
    storeAudit(ledger)
    return quote, nil
}
"#;

const RUST: &str = r#"fn freight_zones(order: &Order) -> Result<(Zone, Zone), ValidationError> {
    let pickup = order.sender.zone.unwrap_or(order.home.zone);
    let destination = order.to.zone;
    if pickup == destination {
        return Err(ValidationError::LocalDelivery);
    }
    Ok((pickup, destination))
}

fn build_estimate(order: &Order) -> Result<Estimate, ValidationError> {
    let (pickup_zone, dropoff_zone) = freight_zones(order)?;
    if pickup_zone.is_empty() {
        return Err(ValidationError::MissingSender);
    }

    let quote = Estimate {
        pickup: pickup_zone,
        account: order.account,
        dropoff: dropoff_zone,
        // other fields
    };
    let audit = Audit {
        agent: order.agent,
        account: order.account,
    };
    store_audit(audit);
    Ok(quote)
}
"#;

fn shipping_outline(extension: &str, template: &str, helper: &str, cap: &str) -> String {
    // Use a wide record so expanding the entire assignment adds unrelated source.
    let fields =
        "Carrier Depot Weight Length Width Height Value Insurance Origin Destination Customs Duty
        Fuel Surcharge Priority Dispatch Arrival Handling Packaging Contract Tariff Currency Price
        Broker Warehouse Pallets Address City Country PostalCode Region Route Fleet Driver Station
        Tracking Warranty Temperature Refrigeration Contents Express Weekend Signature Recipient";
    let fields = if extension == "rs" {
        fields.to_ascii_lowercase()
    } else {
        fields.to_owned()
    };
    let entries = fields
        .split_whitespace()
        .map(|name| format!("        {name}: order.{name},"))
        .collect::<Vec<_>>()
        .join("\n");
    let source = template.replace("        // other fields", &entries);
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(format!("shipping.{extension}")), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_probe"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("PROBE_SESSION_ID")
        .env_remove("PROBE_DEBUG")
        .env_remove("DEBUG")
        .args([
            "search",
            &format!("How does {helper} validate the dropoff location?"),
            ".",
            "--max-tokens",
            cap,
            "--format",
            "outline",
            "--session",
            "first",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let page = String::from_utf8(output.stdout).unwrap();
    assert!(!page.contains("Audit"), "{page}");
    assert!(
        !page.to_ascii_lowercase().contains("order.refrigeration"),
        "{page}"
    );
    page
}

fn assert_ordered(page: &str, lines: &[&str]) {
    let mut tail = page;
    for line in lines {
        assert_eq!(
            page.matches(*line).count(),
            1,
            "expected {line} once in {page}"
        );
        tail = tail
            .split_once(*line)
            .unwrap_or_else(|| panic!("out of order {line} in {page}"))
            .1;
    }
}

#[test]
fn go_addressed_literal_keeps_the_binding_for_both_fields() {
    for cap in ["2000", "5000"] {
        let page = shipping_outline("go", GO, "freightZones", cap);
        assert_ordered(
            &page,
            &[
                "pickupZone, dropoffZone, err := freightZones(order)",
                "quote := &Estimate{",
                "PickupZone: pickupZone,",
                "DropoffZone: dropoffZone,",
                "return quote, nil",
            ],
        );
    }
}

#[test]
fn rust_struct_keeps_the_binding_for_a_selected_interior_field() {
    for cap in ["2000", "5000"] {
        let page = shipping_outline("rs", RUST, "freight_zones", cap);
        assert_ordered(
            &page,
            &[
                "let (pickup_zone, dropoff_zone) = freight_zones(order)?;",
                "let quote = Estimate {",
                "dropoff: dropoff_zone,",
                "Ok(quote)",
            ],
        );
    }
}
