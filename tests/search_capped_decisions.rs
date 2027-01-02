//! Compact decision bodies can be displaced by unrelated matches at the
//! result boundary, even when the requested code fits the token budget.
use std::{fs, process::Command};

fn pages<const N: usize>(
    files: &[(&str, &str)],
    question: &str,
    limit: &str,
    flags: &[&str],
) -> [String; N] {
    let dir = tempfile::tempdir().unwrap();
    for (name, source) in files {
        fs::write(dir.path().join(name), source).unwrap();
    }
    std::array::from_fn(|_| {
        let output = Command::new(env!("CARGO_BIN_EXE_probe"))
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env("NO_COLOR", "1")
            .env_remove("PROBE_SESSION_ID")
            .env_remove("PROBE_DEBUG")
            .env_remove("DEBUG")
            .args([
                "search",
                question,
                ".",
                "--session",
                "capped",
                "--max-results",
                limit,
            ])
            .args(flags)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    })
}

const TICKETS: &str = r#"package tickets

type Ticket int

func NewTicket(counter int, fleet int) Ticket {
    return FromNumber(counter*1000 + fleet)
}

func FromNumber(number int) Ticket {
    return Ticket(number)
}

type Fleet struct {
    last int
    ID int
}

func (f *Fleet) Issue() Ticket {
    counter := readCounter()
    if counter <= f.last {
        counter = f.last + 1
    }
    f.last = counter
    return NewTicket(counter, f.ID)
}
"#;
const VEHICLES: &str = r#"package tickets

func GenerateVehicle() *Vehicle {
    return &Vehicle{created: now()}
}

func (v *Vehicle) Equal(other *Vehicle) bool {
    return v.key == other.key
}
"#;
const TICKET_QUESTION: &str = "What happens when the fleet generating tickets sees equal or decreasing values and which values feed the ticket?";

#[test]
fn guarded_caller_can_share_a_page_with_the_direct_callee() {
    let files = [("ticket.go", TICKETS), ("vehicle.go", VEHICLES)];
    let [first, next] = pages(&files, TICKET_QUESTION, "2", &[]);
    assert!(
        first.contains("return Ticket(number)") && first.contains("called from"),
        "{first}"
    );
    assert!(!first.contains("counter = f.last + 1"), "{first}");
    assert!(
        next.contains("counter = f.last + 1") && !next.contains("return Ticket(number)"),
        "{next}"
    );

    let [first, next] = pages(&files, TICKET_QUESTION, "3", &[]);
    assert!(
        first.contains("return Ticket(number)") && first.contains("called from"),
        "{first}"
    );
    assert!(
        first.contains("counter = f.last + 1") && first.contains("return NewTicket(counter, f.ID)"),
        "{first}"
    );
    assert!(!first.contains("GenerateVehicle"), "{first}");
    assert!(
        next.contains("GenerateVehicle") && !next.contains("counter = f.last + 1"),
        "{next}"
    );
}

#[test]
fn a_guarded_caller_cannot_displace_a_stronger_cross_file_match() {
    let tickets = TICKETS.replace(
        "func NewTicket",
        "// NewTicket combines the fleet and counter values to generate a ticket.\nfunc NewTicket",
    );
    let vehicles = VEHICLES.replace(
        "func GenerateVehicle",
        "// Equal values.\nfunc GenerateVehicle",
    );
    // With no direct callee the cross-file match is the sole companion.
    // With the callee it still outranks the guarded caller.
    for (limit, source) in [
        ("2", tickets.replace("return FromNumber", "return Ticket")),
        ("3", tickets),
    ] {
        let files = [
            ("ticket.go", source.as_str()),
            ("vehicle.go", vehicles.as_str()),
        ];
        let [first] = pages(&files, TICKET_QUESTION, limit, &[]);
        assert!(
            first.contains("GenerateVehicle") && !first.contains("counter = f.last + 1"),
            "{first}"
        );
    }
}

#[test]
fn a_guarded_caller_must_fit_the_remaining_page_budget() {
    let files = [("ticket.go", TICKETS), ("vehicle.go", VEHICLES)];
    for (flag, limit, label) in [
        ("--max-bytes", "240", "Total bytes returned: "),
        ("--max-tokens", "70", "Total tokens returned: "),
    ] {
        let [first] = pages(&files, TICKET_QUESTION, "3", &[flag, limit]);
        let used: usize = first
            .lines()
            .find_map(|s| s.strip_prefix(label))
            .unwrap()
            .parse()
            .unwrap();
        assert!(used <= limit.parse::<usize>().unwrap(), "{first}");
        assert!(
            first.contains("return Ticket(number)") && first.contains("GenerateVehicle"),
            "{first}"
        );
        assert!(!first.contains("counter = f.last + 1"), "{first}");
    }
}

#[test]
fn a_deadline_check_stays_with_the_assignment_without_inventing_a_call() {
    let lease = r#"package ledger

type Lease struct {
    Current int
    Delay int
    NextChargeAt int
}

// Reset clears the lease before a renewal.
func (l *Lease) Reset() {
    if l == nil {
        return
    }
    l.Current = 0
    l.NextChargeAt = 0
}

func (l *Lease) DelayTicks() int {
    return 60 * l.Delay
}

// SetLease updates the lease and schedules the next charge after a delay.
func (l *Lease) SetLease(lease int) {
    l.Current = lease
    l.Touch()
}

// Touch schedules the next renewal.
func (l *Lease) Touch() {
    l.NextChargeAt = now() + l.DelayTicks()
}

func (l *Lease) Expired() bool {
    return now() > l.NextChargeAt
}
"#;
    let rent = r#"package ledger

func NewRent(client *Client) *Rent {
    return &Rent{storage: open(client)}
}
"#;
    let files = [("lease.go", lease), ("rent.go", rent)];
    let question = "How does updating a rent lease schedule the next charge, is expiry inclusive at the deadline and which fields are cleared on reinitialization?";
    let [output] = pages(&files, question, "5", &[]);
    assert!(
        output.contains("l.NextChargeAt = now() + l.DelayTicks()"),
        "{output}"
    );
    assert!(output.contains("return now() > l.NextChargeAt"), "{output}");
    assert_eq!(output.matches("called from").count(), 1, "{output}");
    assert!(!output.contains("NewRent"), "{output}");
}
