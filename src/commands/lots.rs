//! `wfr lots closed|open` — tax lots, from the CSV exports the web app's
//! "Closed tax lots" page links to.
//!
//! VERIFIED-LIVE (2026-12-30): `GET /api/wealthfront_accounts/<n>/closed-tax-lots-csv`
//! and `…/open-tax-lots-csv` answer `text/csv`. `<n>` is the account's
//! numeric id, not the `ACCB-…` id every other read takes; the numeric id comes
//! from `GET /api/wealthfront_accounts/all-accounts`, which lists both
//! (`accountId`, `externalizedAccountId`) with each account's `accountType`
//! and `type`. `docs/api.md` §4.1 has the shapes.
//!
//! The closed export is a header and one row per closed lot. The open export
//! puts one line above its header (the account's masked label and an "as of"
//! date); the reader finds the header by its column names, takes the date
//! from that line and keeps nothing else of it.

use pk_cli_core::{output, CliError, Money};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use super::{records, Ctx};
use crate::client::Wf;
use crate::csv;

/// The document each export reads into: the family list shape, rows in
/// `items`, one schema per export so a consumer storing feeds by schema
/// keeps the two apart.
pub const CLOSED_SCHEMA: &str = "closed-tax-lot-list/v1";
pub const OPEN_SCHEMA: &str = "open-tax-lot-list/v1";

pub const ALL_ACCOUNTS: &str = "/api/wealthfront_accounts/all-accounts";

/// The account kind (`all-accounts` `type`) that holds no securities: a
/// cash account answers the header alone, so it is not read. Every other
/// kind is, an unknown or missing one included: a kind Wealthfront adds
/// later must not drop an account's lots from the document unnoticed.
const CASH: &str = "cash-account";

/// Which export to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    Closed,
    Open,
}

impl Which {
    fn slug(self) -> &'static str {
        match self {
            Which::Closed => "closed-tax-lots-csv",
            Which::Open => "open-tax-lots-csv",
        }
    }

    pub fn schema(self) -> &'static str {
        match self {
            Which::Closed => CLOSED_SCHEMA,
            Which::Open => OPEN_SCHEMA,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Which::Closed => "closed",
            Which::Open => "open",
        }
    }

    /// The columns a row cannot be read without, as [`csv::norm_header`]
    /// spells them.
    fn required(self) -> &'static [&'static str] {
        match self {
            Which::Closed => &[SYMBOL, ACQUIRED, CLOSED, QUANTITY, COST_BASIS, PROCEEDS],
            Which::Open => &[SYMBOL, ACQUIRED, QUANTITY, COST_BASIS],
        }
    }

    /// The columns the human table shows, by DTO field.
    fn columns(self) -> &'static [&'static str] {
        match self {
            Which::Closed => &[
                "closed",
                "symbol",
                "acquired",
                "quantity",
                "cost_basis",
                "proceeds",
                "realized_gain",
            ],
            Which::Open => &[
                "symbol",
                "acquired",
                "quantity",
                "cost_basis",
                "market_value",
                "unrealized_gain",
            ],
        }
    }
}

// The headers, normalized (`csv::norm_header`): case and spacing do not count.
const SYMBOL: &str = "symbol";
const NAME: &str = "display name";
const ACQUIRED: &str = "date acquired";
const CLOSED: &str = "closed date";
const QUANTITY: &str = "quantity";
const COST_BASIS: &str = "cost basis";
const PROCEEDS: &str = "total proceeds";
const REALIZED: &str = "realized gain/loss";
const MARKET_VALUE: &str = "market value";
const UNREALIZED: &str = "unrealized gain/loss";

// One lot. Dates are ISO, amounts and quantities plain decimal strings (a
// quantity keeps every decimal place the export gives). `closed`,
// `proceeds` and `realized_gain` are a closed lot's; `market_value` and
// `unrealized_gain` an open lot's, on its account's `as_of` day. A gain the
// export leaves blank is computed from the lot's own two amounts; a field
// that cannot be read or computed is absent. `account_id` and
// `account_type` name the account the lot is in (`lots` sets them; the MCP
// tool, which reads one account, leaves them out of its items and its
// schema). Plain comments: doc
// comments would enter the MCP tool's output schema and its size budget.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Lot {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub account_type: Option<String>,
    pub symbol: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub acquired: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed: Option<String>,
    pub quantity: String,
    pub cost_basis: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proceeds: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub realized_gain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub market_value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unrealized_gain: Option<String>,
}

/// One export, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lots {
    /// The day the open export's values are for, from its first line.
    pub as_of: Option<String>,
    pub lots: Vec<Lot>,
    /// Data rows that could not be read (a required cell missing, or not a
    /// date, an amount or a quantity): in no lot, counted.
    pub unreadable: usize,
}

/// One account of `all-accounts`, as the lots reads need it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// The `ACCB-…` id every other read takes.
    pub id: String,
    /// The numeric id the export routes take.
    pub numeric: String,
    /// `accountType`: JOINT, PERSONAL, IRA_ROTH_NEW, PERSONAL_CASH, ...
    pub kind: Option<String>,
    /// `type`: investment-account, stock-portfolio-account, cash-account.
    pub family: Option<String>,
}

impl Account {
    fn holds_lots(&self) -> bool {
        self.family.as_deref() != Some(CASH)
    }
}

/// One account's part of a lot-list document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccountRead {
    pub account_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    #[serde(skip_serializing_if = "is_zero")]
    pub unreadable: usize,
}

/// The `closed-tax-lot-list/v1` or `open-tax-lot-list/v1` document: every
/// account read, and their lots in `items`, each naming its account.
#[derive(Debug, Clone, Serialize)]
pub struct Dto {
    pub schema: &'static str,
    pub accounts: Vec<AccountRead>,
    pub items: Vec<Lot>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// Which accounts a read covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// One account, by its `ACCB-…` id or its numeric one.
    One(String),
    /// Every account but the cash accounts.
    All,
}

/// Every account `all-accounts` lists. An unrecognized envelope, or a list
/// whose records carry neither id, is a changed response (exit 5), never
/// an account that is not there.
pub fn accounts(all: &Value) -> Result<Vec<Account>, CliError> {
    let rows = records(all, &["accounts"], "account", ALL_ACCOUNTS)?;
    let str_of = |v: &Value, k: &str| -> Option<String> {
        match v.get(k)? {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    };
    // A record missing an id is skipped only when it is a cash account: any
    // other would leave its lots out of an every-account read unnoticed.
    let mut list: Vec<Account> = Vec::new();
    for r in rows.iter() {
        let family = str_of(r, "type");
        match (str_of(r, "externalizedAccountId"), str_of(r, "accountId")) {
            (Some(id), Some(numeric)) => list.push(Account {
                id,
                numeric,
                kind: str_of(r, "accountType"),
                family,
            }),
            _ if family.as_deref() == Some(CASH) => {}
            _ => {
                return Err(CliError::Upstream(format!(
                    "{ALL_ACCOUNTS} listed an account of type `{}` without both \
                     `externalizedAccountId` and `accountId`: its shape changed; compare \
                     `wfr api GET {ALL_ACCOUNTS}` with docs/api.md §4.1",
                    family.as_deref().unwrap_or("(none)")
                )));
            }
        }
    }
    if list.is_empty() {
        return Err(CliError::Upstream(format!(
            "{ALL_ACCOUNTS} listed no account with both `externalizedAccountId` and \
             `accountId`: its shape changed; compare `wfr api GET {ALL_ACCOUNTS}` with \
             docs/api.md §4.1"
        )));
    }
    Ok(list)
}

fn is_numeric(account: &str) -> bool {
    !account.is_empty() && account.chars().all(|c| c.is_ascii_digit())
}

/// The date of a record holding `as of <date>`, the open export's first line.
fn as_of(record: &[String]) -> Option<String> {
    let line = record.join(",");
    let at = line.to_ascii_lowercase().find("as of")?;
    let rest = line.get(at + "as of".len()..)?.trim();
    csv::parse_date(rest.split_whitespace().next()?)
}

/// A share count: digits with at most one decimal point, no sign.
fn quantity(raw: &str) -> Option<String> {
    let s = raw.trim().replace(',', "");
    let (whole, frac) = s.split_once('.').unwrap_or((&s, ""));
    let digits = |p: &str| p.chars().all(|c| c.is_ascii_digit());
    let any = !whole.is_empty() || !frac.is_empty();
    (any && digits(whole) && digits(frac)).then(|| s.clone())
}

fn amount(raw: &str) -> Option<String> {
    csv::parse_amount(raw).map(|m| m.amount)
}

/// Exact cents of a decimal amount string (at most two places).
pub(crate) fn cents(amount: &str) -> Option<i64> {
    super::networth::to_cents(amount)
}

/// `a − b` of two decimal amounts, exact in cents.
fn difference(a: &str, b: &str) -> Option<String> {
    Some(Money::from_cents(cents(a)?.checked_sub(cents(b)?)?).amount)
}

/// Read one export. The header is the first record that names every
/// required column; a record above it is a preamble, read only for its
/// "as of" date. No such header is a changed export, never zero lots.
pub fn parse(which: Which, text: &str) -> Result<Lots, CliError> {
    let records = csv::parse(text);
    let required = which.required();
    let normalized =
        |r: &[String]| -> Vec<String> { r.iter().map(|h| csv::norm_header(h)).collect() };
    let header_at = records.iter().position(|r| {
        let names = normalized(r);
        required.iter().all(|want| names.iter().any(|n| n == want))
    });
    let Some(header_at) = header_at else {
        return Err(CliError::Upstream(format!(
            "the {0} tax-lot export has no header naming {1}: its format changed; compare \
             `wfr lots {0} --raw` with docs/api.md §4.1",
            which.word(),
            required.join(", "),
        )));
    };
    let as_of = records[..header_at].iter().find_map(|r| as_of(r));
    let names = normalized(&records[header_at]);
    let col = |name: &str| names.iter().position(|n| n == name);
    let cell = |rec: &[String], name: &str| -> Option<String> {
        let v = rec.get(col(name)?)?.trim();
        (!v.is_empty()).then(|| v.to_string())
    };
    let read = |rec: &[String]| -> Option<Lot> {
        let mut lot = Lot {
            symbol: cell(rec, SYMBOL)?.to_ascii_uppercase(),
            name: cell(rec, NAME),
            acquired: csv::parse_date(&cell(rec, ACQUIRED)?)?,
            quantity: quantity(&cell(rec, QUANTITY)?)?,
            cost_basis: amount(&cell(rec, COST_BASIS)?)?,
            ..Lot::default()
        };
        match which {
            Which::Closed => {
                let proceeds = amount(&cell(rec, PROCEEDS)?)?;
                lot.closed = Some(csv::parse_date(&cell(rec, CLOSED)?)?);
                lot.realized_gain = cell(rec, REALIZED)
                    .and_then(|v| amount(&v))
                    .or_else(|| difference(&proceeds, &lot.cost_basis));
                lot.proceeds = Some(proceeds);
            }
            Which::Open => {
                lot.market_value = cell(rec, MARKET_VALUE).and_then(|v| amount(&v));
                lot.unrealized_gain = cell(rec, UNREALIZED)
                    .and_then(|v| amount(&v))
                    .or_else(|| difference(lot.market_value.as_deref()?, &lot.cost_basis));
            }
        }
        Some(lot)
    };

    let mut lots = Vec::new();
    let mut unreadable = 0;
    for rec in records[header_at + 1..]
        .iter()
        .filter(|r| !csv::is_blank(r))
    {
        match read(rec) {
            Some(lot) => lots.push(lot),
            None => unreadable += 1,
        }
    }
    Ok(Lots {
        as_of,
        lots,
        unreadable,
    })
}

/// The export's route for an account's numeric id.
fn route(numeric: &str, which: Which) -> String {
    format!("/api/wealthfront_accounts/{numeric}/{}", which.slug())
}

/// One account's export, as text, by its `ACCB-…` id or its numeric one.
pub fn fetch(ctx: &Ctx, account: &str, which: Which) -> Result<String, CliError> {
    let wf = ctx.client()?;
    let numeric = find(&accounts(&wf.get_json(ALL_ACCOUNTS)?)?, account)?.numeric;
    wf.get_text(&route(&numeric, which))
}

/// The account `id` names, by its `ACCB-…` id or its numeric one: either
/// way the document names it by the `ACCB-…` id, with its type.
fn find(list: &[Account], id: &str) -> Result<Account, CliError> {
    let numeric = is_numeric(id);
    let hit = list
        .iter()
        .find(|a| if numeric { a.numeric == id } else { a.id == id });
    hit.cloned().ok_or_else(|| {
        CliError::NotFound(format!(
            "account {id} is not in {ALL_ACCOUNTS}; list ids with `wfr accounts list`"
        ))
    })
}

/// Read the export of every account `scope` covers into one document.
/// Every account is read in full or the whole read fails: a document
/// missing an account's lots would read as that account having none.
pub fn read(wf: &Wf, which: Which, scope: &Scope) -> Result<Dto, CliError> {
    let targets: Vec<Account> = match scope {
        Scope::One(id) => vec![find(&accounts(&wf.get_json(ALL_ACCOUNTS)?)?, id)?],
        Scope::All => accounts(&wf.get_json(ALL_ACCOUNTS)?)?
            .into_iter()
            .filter(Account::holds_lots)
            .collect(),
    };
    let mut dto = Dto {
        schema: which.schema(),
        accounts: Vec::new(),
        items: Vec::new(),
    };
    let all = *scope == Scope::All;
    for account in targets {
        let read = wf
            .get_text(&route(&account.numeric, which))
            .and_then(|text| parse(which, &text))
            .map_err(|e| naming(&account, which, all, e))?;
        dto.items.extend(read.lots.into_iter().map(|mut lot| {
            lot.account_id = Some(account.id.clone());
            lot.account_type = account.kind.clone();
            lot
        }));
        dto.accounts.push(AccountRead {
            account_id: account.id,
            account_type: account.kind,
            as_of: read.as_of,
            unreadable: read.unreadable,
        });
    }
    Ok(dto)
}

/// An account's failed read, named by the `ACCB-…` id and type `wfr`
/// prints elsewhere rather than the numeric id in the route, with its kind
/// (and so its exit code) kept. In an every-account read, a missing export
/// points at reading the other accounts one at a time.
fn naming(account: &Account, which: Which, all: bool, e: CliError) -> CliError {
    let kind = account.kind.as_deref().unwrap_or("unknown type");
    let say = |m: String| {
        let mut m = format!("account {} ({kind}): {m}", account.id);
        if all {
            m.push_str(&format!(
                "; read the other accounts with `wfr lots {} -a <ACCOUNT_ID>`",
                which.word()
            ));
        }
        m
    };
    match e {
        CliError::NotFound(m) => CliError::NotFound(say(m)),
        CliError::Upstream(m) => CliError::Upstream(say(m)),
        CliError::Auth(m) => CliError::Auth(format!("account {} ({kind}): {m}", account.id)),
        other => other,
    }
}

pub fn list(
    ctx: &Ctx,
    which: Which,
    args: &crate::LotsArgs,
    typed_account: Option<&str>,
) -> Result<(), CliError> {
    let (raw, all) = (args.raw, args.all_accounts);
    // `--json` and `-a` are global, so clap cannot refuse them beside these
    // flags: refused here, before the keychain or the network.
    if raw && ctx.json {
        return Err(CliError::Usage(
            "--raw prints the export as served, not JSON: drop --json".into(),
        ));
    }
    if all && typed_account.is_some() {
        return Err(CliError::Usage(
            "--all-accounts reads every account: drop -a".into(),
        ));
    }
    let scope = if all {
        Scope::All
    } else {
        Scope::One(ctx.account_id()?.to_string())
    };
    if raw {
        let Scope::One(account) = &scope else {
            unreachable!("clap refuses --raw with --all-accounts");
        };
        print!("{}", fetch(ctx, account, which)?);
        return Ok(());
    }
    let dto = read(&ctx.client()?, which, &scope)?;
    let unreadable: usize = dto.accounts.iter().map(|a| a.unreadable).sum();
    if unreadable > 0 && !ctx.quiet {
        eprintln!(
            "note: {unreadable} {0} lot row(s) could not be read and are in no lot \
             (`unreadable` in --json); compare `wfr lots {0} --raw` with docs/api.md §4.1",
            which.word(),
        );
    }
    let value = serde_json::to_value(&dto)
        .map_err(|e| CliError::Upstream(format!("encoding the tax lots: {e}")))?;
    if ctx.json {
        output::json(&value);
        return Ok(());
    }
    let items = value["items"].as_array().cloned().unwrap_or_default();
    let mut columns: Vec<&str> = which.columns().to_vec();
    if all {
        columns.insert(0, "account_id");
    }
    output::table(&output::table_view(&items, &columns));
    for a in &dto.accounts {
        if let Some(day) = &a.as_of {
            println!("{} as of {day}", a.account_id);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CLOSED_CSV: &str = include_str!("../../tests/fixtures/closed-tax-lots.csv");
    const OPEN_CSV: &str = include_str!("../../tests/fixtures/open-tax-lots.csv");

    #[test]
    fn reads_every_closed_lot_with_its_dates_and_amounts() {
        let read = parse(Which::Closed, CLOSED_CSV).unwrap();
        assert_eq!(read.as_of, None);
        assert_eq!(read.unreadable, 1, "the row with no proceeds");
        assert_eq!(read.lots.len(), 3);
        assert_eq!(
            read.lots[0],
            Lot {
                symbol: "AAAA".into(),
                acquired: "2026-03-02".into(),
                closed: Some("2026-04-10".into()),
                quantity: "1.25000000".into(),
                cost_basis: "100.00".into(),
                proceeds: Some("90.00".into()),
                realized_gain: Some("-10.00".into()),
                ..Lot::default()
            }
        );
        assert_eq!(read.lots[1].realized_gain.as_deref(), Some("5.50"));
        // No gain cell: computed from the lot's proceeds and basis.
        assert_eq!(read.lots[2].realized_gain.as_deref(), Some("-1.00"));
        assert_eq!(read.lots[2].quantity, "3");
        // A lowercase symbol cell reads as the ticker.
        assert_eq!(read.lots[2].symbol, "AAAA");
    }

    #[test]
    fn the_open_exports_first_line_gives_its_date_and_nothing_else() {
        let read = parse(Which::Open, OPEN_CSV).unwrap();
        assert_eq!(read.as_of.as_deref(), Some("2026-06-30"));
        assert_eq!(read.unreadable, 0);
        assert_eq!(read.lots.len(), 3);
        let first = &read.lots[0];
        assert_eq!(first.symbol, "AAAA");
        assert_eq!(first.name.as_deref(), Some("Example Fund, Class A"));
        assert_eq!(first.acquired, "2026-05-01");
        assert_eq!(first.cost_basis, "200.00");
        assert_eq!(first.market_value.as_deref(), Some("210.00"));
        assert_eq!(first.unrealized_gain.as_deref(), Some("10.00"));
        assert_eq!(first.closed, None);
        assert_eq!(first.proceeds, None);
        // No gain cell: computed from value and basis; no value, no gain.
        assert_eq!(read.lots[1].unrealized_gain.as_deref(), Some("-5.00"));
        assert_eq!(read.lots[2].market_value, None);
        assert_eq!(read.lots[2].unrealized_gain, None);
        let lots = serde_json::to_value(&read.lots).unwrap();
        assert!(lots[0].get("closed").is_none(), "omitted, not null");
        assert!(lots[0].get("account_id").is_none(), "set only by `read`");
    }

    #[test]
    fn an_export_with_no_header_is_an_error_never_zero_lots() {
        for text in ["", "Date,Amount\n2026-01-01,1.00\n"] {
            let err = parse(Which::Closed, text).unwrap_err();
            assert!(err.to_string().contains("no header"), "{err}");
        }
        // The open export's header does not serve the closed reader.
        assert!(parse(Which::Closed, OPEN_CSV).is_err());
    }

    #[test]
    fn a_header_alone_is_zero_lots() {
        let header = CLOSED_CSV.lines().next().unwrap();
        let read = parse(Which::Closed, &format!("{header}\n")).unwrap();
        assert!(read.lots.is_empty());
        assert_eq!(read.unreadable, 0);
    }

    #[test]
    fn header_names_match_whatever_their_case_and_order() {
        let text = "QUANTITY,closed date,Symbol,Total Proceeds,Date Acquired,Cost Basis\n\
                    2,2026-02-03,BBBB,\"$1,010.00\",01/05/2026,\"1,000.00\"\n";
        let read = parse(Which::Closed, text).unwrap();
        assert_eq!(read.lots[0].proceeds.as_deref(), Some("1010.00"));
        assert_eq!(read.lots[0].cost_basis, "1000.00");
        assert_eq!(read.lots[0].acquired, "2026-01-05");
        assert_eq!(read.lots[0].realized_gain.as_deref(), Some("10.00"));
    }

    #[test]
    fn a_quantity_is_an_unsigned_decimal() {
        assert_eq!(quantity("0.12345678").as_deref(), Some("0.12345678"));
        assert_eq!(quantity("1,200").as_deref(), Some("1200"));
        for bad in ["", ".", "-1", "1.2.3", "abc"] {
            assert_eq!(quantity(bad), None, "{bad:?}");
        }
    }

    /// Built at runtime: a literal id beside its label reads as a real one.
    fn all_accounts() -> Value {
        let n = |k: u32| 3_000_000 + k;
        json!([
            {"accountId": n(1), "externalizedAccountId": "ACCT-XXXX-0001",
             "accountType": "PERSONAL_CASH", "type": "cash-account"},
            {"accountId": n(2).to_string(), "externalizedAccountId": "ACCT-XXXX-0002",
             "accountType": "JOINT", "type": "investment-account"},
            {"accountId": n(3), "externalizedAccountId": "ACCT-XXXX-0003",
             "accountType": "IRA_ROTH_NEW", "type": "investment-account"}
        ])
    }

    #[test]
    fn accounts_are_listed_with_both_ids_and_their_kinds() {
        let list = accounts(&all_accounts()).unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[1].numeric, (3_000_000 + 2).to_string());
        assert_eq!(list[1].kind.as_deref(), Some("JOINT"));
        assert!(!list[0].holds_lots() && list[1].holds_lots() && list[2].holds_lots());
        assert_eq!(find(&list, "ACCT-XXXX-0003").unwrap().numeric, "3000003");
        // A numeric id finds the same account, named by its ACCB-style id.
        let by_number = find(&list, "3000003").unwrap();
        assert_eq!(by_number.id, "ACCT-XXXX-0003");
        assert_eq!(by_number.kind.as_deref(), Some("IRA_ROTH_NEW"));
        assert!(matches!(find(&list, "3000009"), Err(CliError::NotFound(_))));
        // An unknown or missing kind is read: only a cash account is not.
        let unknown = |family: Option<&str>| Account {
            family: family.map(str::to_string),
            ..list[1].clone()
        };
        assert!(unknown(Some("crypto-account")).holds_lots());
        assert!(unknown(None).holds_lots());
        assert!(matches!(
            find(&list, "ACCT-XXXX-0009"),
            Err(CliError::NotFound(_))
        ));
    }

    #[test]
    fn a_changed_account_list_is_upstream_not_a_missing_account() {
        // An investment record without its numeric id fails the list, even
        // beside readable ones; a cash record without one is skipped.
        let mut renamed = all_accounts();
        renamed[2].as_object_mut().unwrap().remove("accountId");
        let err = accounts(&renamed).unwrap_err();
        assert!(err.to_string().contains("investment-account"), "{err}");
        let mut cash = all_accounts();
        cash[0].as_object_mut().unwrap().remove("accountId");
        assert_eq!(accounts(&cash).unwrap().len(), 2);
        for changed in [json!({"other": []}), json!([{"id": 1}]), json!([])] {
            let err = accounts(&changed).unwrap_err();
            assert!(matches!(err, CliError::Upstream(_)), "{changed}: {err}");
        }
    }

    /// Answer `all-accounts`, then each account's export by its route.
    fn server(
        expected: usize,
        exports: &'static [(&'static str, &'static str)],
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let all = all_accounts().to_string();
        crate::loopback::serve(expected, move |req| {
            let path = req
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_string();
            if path == ALL_ACCOUNTS {
                return crate::loopback::response(
                    "200 OK",
                    &["Content-Type: application/json"],
                    &all,
                );
            }
            match exports.iter().find(|(p, _)| *p == path) {
                Some((_, body)) => {
                    crate::loopback::response("200 OK", &["Content-Type: text/csv"], body)
                }
                None => crate::loopback::response("404 Not Found", &[], ""),
            }
        })
    }

    #[test]
    fn every_account_but_the_cash_ones_is_read_and_tagged() {
        const EXPORTS: &[(&str, &str)] = &[
            (
                "/api/wealthfront_accounts/3000002/open-tax-lots-csv",
                include_str!("../../tests/fixtures/open-tax-lots.csv"),
            ),
            (
                "/api/wealthfront_accounts/3000003/open-tax-lots-csv",
                "XXXX0000 as of 06/29/2026\nSymbol,Display Name,Date acquired,Cost Basis,\
                 Quantity,Market Value,Unrealized Gain/Loss\n",
            ),
        ];
        let (base, handle) = server(3, EXPORTS);
        let wf = Wf::with_base(base).expect("client builds");
        let dto = read(&wf, Which::Open, &Scope::All).unwrap();
        let paths: Vec<String> = handle
            .join()
            .unwrap()
            .iter()
            .map(|r| r.split_whitespace().nth(1).unwrap_or_default().to_string())
            .collect();
        assert_eq!(paths[0], ALL_ACCOUNTS);
        assert_eq!(paths.len(), 3, "the cash account is not read: {paths:?}");
        let ids: Vec<&str> = dto.accounts.iter().map(|a| a.account_id.as_str()).collect();
        assert_eq!(ids, ["ACCT-XXXX-0002", "ACCT-XXXX-0003"]);
        assert_eq!(dto.accounts[1].as_of.as_deref(), Some("2026-06-29"));
        assert_eq!(dto.items.len(), 3);
        assert!(dto.items.iter().all(|l| {
            l.account_id.as_deref() == Some("ACCT-XXXX-0002")
                && l.account_type.as_deref() == Some("JOINT")
        }));
        let v = serde_json::to_value(&dto).unwrap();
        assert_eq!(v["schema"], OPEN_SCHEMA);
        assert!(
            !v.to_string().contains("XXXX0000"),
            "the first line's account label never reaches the document"
        );
        assert!(
            v["accounts"][0].get("unreadable").is_none(),
            "zero is omitted"
        );
    }

    #[test]
    fn one_account_whose_export_is_missing_fails_the_whole_read() {
        const EXPORTS: &[(&str, &str)] = &[(
            "/api/wealthfront_accounts/3000002/closed-tax-lots-csv",
            include_str!("../../tests/fixtures/closed-tax-lots.csv"),
        )];
        let (base, handle) = server(3, EXPORTS);
        let wf = Wf::with_base(base).expect("client builds");
        let err = read(&wf, Which::Closed, &Scope::All).unwrap_err();
        // Named by the id and type wfr prints elsewhere, with the way to
        // read the other accounts; the kind (exit 4) is kept.
        let CliError::NotFound(message) = &err else {
            panic!("{err}");
        };
        assert!(
            message.starts_with("account ACCT-XXXX-0003 (IRA_ROTH_NEW):")
                && message.contains("wfr lots closed -a <ACCOUNT_ID>"),
            "{message}"
        );
        handle.join().unwrap();
    }

    #[test]
    fn one_account_by_its_id_reads_its_export_and_counts_unreadable_rows() {
        const EXPORTS: &[(&str, &str)] = &[(
            "/api/wealthfront_accounts/3000002/closed-tax-lots-csv",
            include_str!("../../tests/fixtures/closed-tax-lots.csv"),
        )];
        let (base, handle) = server(2, EXPORTS);
        let wf = Wf::with_base(base).expect("client builds");
        let dto = read(&wf, Which::Closed, &Scope::One("ACCT-XXXX-0002".into())).unwrap();
        handle.join().unwrap();
        assert_eq!(dto.items.len(), 3);
        assert_eq!(serde_json::to_value(&dto).unwrap()["schema"], CLOSED_SCHEMA);
        assert_eq!(dto.accounts[0].unreadable, 1);
        let v = serde_json::to_value(&dto).unwrap();
        assert_eq!(v["accounts"][0]["unreadable"], 1);
    }
}
