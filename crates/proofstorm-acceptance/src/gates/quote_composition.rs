//! Native invoice/payment composition with independent command receipts and
//! exact passive settlement observations.

use std::{
    fs,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::{GateContext, cell, http, json as expect, native::omit_native_request_source};

fn cell_document() -> Value {
    json!({
        "api_version": "proofstorm/v1alpha1",
        "name": "quote-composition",
        "components": [
            {"id": "chain", "kind": "bitcoin", "implementation": "bitcoin-core", "version": "32.1", "config_version": "bitcoin-core/31/v1", "control": "cell", "config": {}},
            {"id": "mint-lnd", "kind": "lightning", "implementation": "lnd", "version": proofstorm_core::LND_VERSION, "config_version": "lnd/0.20/v1", "control": "cell", "config": {"alias": "quote-mint"}},
            {"id": "payer-lnd", "kind": "lightning", "implementation": "lnd", "version": proofstorm_core::LND_VERSION, "config_version": "lnd/0.20/v1", "control": "cell", "config": {"alias": "quote-payer"}},
            {"id": "mint", "kind": "mint", "implementation": "cdk", "version": proofstorm_core::CDK_VERSION, "config_version": "cdk-mintd/0.18/v1", "control": "target", "config": {"name": "Quote Composition Mint"}},
            {"id": "payer-wallet", "kind": "wallet", "implementation": "nutshell-wallet", "version": "0.22.1", "config_version": "nutshell-wallet/0.20/v1", "control": "cell", "config": {}},
            {"id": "recipient-wallet", "kind": "wallet", "implementation": "nutshell-wallet", "version": "0.22.1", "config_version": "nutshell-wallet/0.20/v1", "control": "cell", "config": {}}
        ],
        "links": [
            {"id": "mint-chain", "kind": "chain_backend", "from": "mint-lnd", "to": "chain", "binding": {"type": "chain", "network": "regtest"}},
            {"id": "payer-chain", "kind": "chain_backend", "from": "payer-lnd", "to": "chain", "binding": {"type": "chain", "network": "regtest"}},
            {"id": "mint-bolt11", "kind": "payment_backend", "from": "mint", "to": "mint-lnd", "binding": {"type": "payment", "method": "bolt11", "unit": "sat"}}
        ],
        "policy": {"allow": ["component.forensics"], "limits": {"max_components": 16, "max_links": 32, "max_config_bytes": 32768}}
    })
}

fn assert_no_invoice(value: &Value, label: &str) -> Result<()> {
    let serialized = serde_json::to_string(value)?.to_ascii_lowercase();
    if serialized.contains("lnbcrt") || serialized.contains("payment_request") {
        bail!("{label} disclosed a Lightning invoice");
    }
    Ok(())
}

/// Listens like an open page does. Without one, the GUI doesn't hurry to read
/// a balance again after an action.
fn open_page(url: &str) -> Result<Child> {
    Command::new("curl")
        .args(["-q", "--noproxy", "*", "--silent", "--no-buffer"])
        .arg(format!("{url}/v1/events"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("start the page that stays open")
}

/// Makes the 200 sat payment `pay` with the GUI open, and checks that the live
/// view reports it: the channel, the direction and the amount.
fn live_payment(
    context: &GateContext,
    instance: &str,
    pay: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let record = context.installation.home.join("gui-process.json");
    ensure!(
        !record.exists(),
        "gate requires its owned GUI to be stopped"
    );
    context.cli(&["gui", "start", "--allow-development"])?;
    let mut page = None;
    let outcome = (|| {
        let record: Value = serde_json::from_slice(&fs::read(&record)?)?;
        let port = record["port"].as_u64().context("GUI port missing")?;
        let url = format!("http://127.0.0.1:{port}");
        page = Some(open_page(&url)?);
        // A move needs a reading from before the payment.
        let started = Instant::now();
        let id = loop {
            let system = http::get_json(&format!("{url}/v1/system"))?;
            let read = system["cells"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|cell| cell["name"] == instance)
                .filter(|cell| {
                    cell["balances"].as_array().is_some_and(|balances| {
                        ["payer-lnd", "mint-lnd"].iter().all(|node| {
                            balances.iter().any(|balance| {
                                balance["component"] == *node
                                    && balance["lightning"]["channels"]
                                        .as_array()
                                        .is_some_and(|channels| !channels.is_empty())
                            })
                        })
                    })
                });
            if let Some(cell) = read {
                break expect::string(cell, "/id")?.to_owned();
            }
            ensure!(
                started.elapsed() < Duration::from_secs(60),
                "the GUI did not read the channel: {system}"
            );
            std::thread::sleep(Duration::from_millis(500));
        };
        pay()?;
        let paid = Instant::now();
        loop {
            let live = http::get_json(&format!("{url}/v1/live?instance_id={id}"))?;
            assert_no_invoice(&live, "live view")?;
            let payments = live["moves"]
                .as_array()
                .context("live moves missing")?
                .iter()
                .filter(|change| change["kind"] == "channel")
                .collect::<Vec<_>>();
            if let [payment] = payments[..] {
                ensure!(
                    payment["from"] == "payer-lnd"
                        && payment["to"] == "mint-lnd"
                        && payment["msat"] == 200_000,
                    "the live view reported another payment: {payment}"
                );
                eprintln!(
                    "The live view reported the payment {} ms after it was recorded",
                    paid.elapsed().as_millis()
                );
                return Ok(());
            }
            ensure!(
                payments.is_empty(),
                "one payment was reported as several: {live}"
            );
            ensure!(
                paid.elapsed() < Duration::from_secs(20),
                "the live view did not report the payment: {live}"
            );
            std::thread::sleep(Duration::from_millis(250));
        }
    })();
    if let Some(mut page) = page {
        page.kill()?;
        page.wait()?;
    }
    let stopped = context.cli(&["gui", "stop"]);
    outcome?;
    stopped?;
    Ok(())
}

pub fn run(context: &GateContext) -> Result<()> {
    let run = &context.run_id;
    let instance = format!("quote-composition-instance-{run}");

    // The GUI shows this workspace only.
    let workspace = proofstorm_app::config::DEFAULT_WORKSPACE;
    let mut client = context.default_session(workspace, "quote-agent")?;

    let preview = client.call(
        "cell_plan",
        json!({"name":instance,"cell":context.document(cell_document())?,"request_id":format!("create-{run}")}),
    )?;
    crate::cell::review(&mut client, &preview)?;
    crate::cell::apply(&mut client, &preview)?;
    cell::wait_phase(&mut client, &instance, "ready", 200, Duration::from_secs(3))?;

    crate::native::bootstrap(
        &mut client,
        &instance,
        "bootstrap",
        "chain",
        "mint-lnd",
        "payer-lnd",
        50_000_000,
        10_000_000,
        5_000_000,
    )?;

    let mut native = crate::native::Session::new(&mut client, &instance);
    for (operation, wallet) in [
        ("initialize-payer", "payer-wallet"),
        ("initialize-recipient", "recipient-wallet"),
    ] {
        native.nutshell_initialize(wallet, "mint", operation)?;
    }
    native.nutshell_fund("payer-wallet", "mint", "payer-lnd", "fund-payer", 1000)?;

    let composed_quote =
        native.nutshell_invoice("recipient-wallet", "mint", "compose-invoice", 100)?;
    let composed_invoice = native.nutshell_invoice_projection(
        "recipient-wallet",
        "mint",
        "compose-invoice-read",
        &composed_quote,
        100,
    )?;
    let before = native.nutshell_balance("payer-wallet", "mint", "compose-before")?;
    let paid_content = native.nutshell_melt(
        "payer-wallet",
        "mint",
        "compose-pay",
        expect::string(&composed_invoice, "/payment_request")?,
        100,
    )?;
    anyhow::ensure!(
        paid_content["state"] == "PAID",
        "native payment did not settle"
    );
    let after = native.nutshell_balance("payer-wallet", "mint", "compose-after")?;
    anyhow::ensure!(
        before
            .checked_sub(after)
            .is_some_and(|spent| (100..=110).contains(&spent)),
        "native payment moved an unexpected amount"
    );
    native.nutshell_claim(
        "recipient-wallet",
        "mint",
        "compose-claim",
        &composed_quote,
        100,
    )?;
    anyhow::ensure!(
        native.nutshell_balance("recipient-wallet", "mint", "compose-received")? == 100,
        "recipient did not receive 100 sat"
    );

    let external_quote =
        native.nutshell_invoice("recipient-wallet", "mint", "external-invoice", 200)?;
    let external_invoice = native.nutshell_invoice_projection(
        "recipient-wallet",
        "mint",
        "external-invoice-read",
        &external_quote,
        200,
    )?;
    live_payment(context, &instance, || {
        let external_payment = native.projected(
            "payer-lnd",
            "external-lightning-pay",
            &format!(
                "{} payinvoice --force --json {}",
                crate::native::LND,
                crate::native::quote(expect::string(&external_invoice, "/payment_request")?)
            ),
            &json!({"mode":"json_fields","fields":["status","value_sat"]}),
        )?;
        ensure!(
            external_payment == json!({"status":"SUCCEEDED","value_sat":"200"}),
            "external payment did not settle"
        );
        Ok(())
    })?;

    let claim_content = native.nutshell_claim(
        "recipient-wallet",
        "mint",
        "external-claim",
        &external_quote,
        200,
    )?;
    anyhow::ensure!(
        native.nutshell_balance("recipient-wallet", "mint", "external-claim-balance")? == 300,
        "native claim did not preserve the recipient's earlier payment"
    );
    assert_no_invoice(&claim_content, "passive claim observation")?;
    let claimed = cell::wait_succeeded(&mut client, "external-claim-observe")?;
    expect::equals(&claimed, "/kind", &json!("component_exec_live"))?;

    let mut activity = crate::cell::activity(&mut client, &instance)?;
    omit_native_request_source(&mut activity);
    let activity = json!({"actions": activity});
    for (value, label) in [
        (&paid_content, "native melt observation"),
        (&claimed, "native claim observation"),
        (&activity, "activity outside caller-supplied requests"),
    ] {
        assert_no_invoice(value, label)?;
    }

    let evidence = crate::cell::export(context, &client, &instance)?;
    let mut generated_evidence = evidence.clone();
    crate::native::omit_caller_material(&mut generated_evidence)?;
    assert_no_invoice(
        &generated_evidence,
        "evidence outside caller-supplied native requests",
    )?;

    client.call("cell_remove", json!({"name": instance}))?;
    let closed = cell::wait_phase(
        &mut client,
        &instance,
        "closed",
        100,
        Duration::from_secs(3),
    )?;
    if !expect::boolean(&closed, "/teardown_receipt/verified_absent")? {
        bail!("quote composition cell teardown was not verified: {closed}");
    }
    println!(
        "Quote composition acceptance passed: native invoices, wallet and external payments, claims, retries, balances, the live view and receipt non-disclosure are verified"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_native_input_does_not_exempt_receipts_or_typed_requests() {
        let mut journal = vec![json!({"kind":"component_exec_live",
            "request":{"script":"lncli payinvoice lnbcrt-caller-supplied"},
            "artifact":{"stdout":"claim complete"}})];
        omit_native_request_source(&mut journal);
        assert!(assert_no_invoice(&json!(journal), "native input").is_ok());
        journal[0]["artifact"]["stdout"] = json!("lnbcrt-generated");
        assert!(assert_no_invoice(&json!(journal), "generated receipt").is_err());

        let mut typed = vec![json!({"kind":"wallet_invoice",
            "request":{"payment_request":"lnbcrt-generated"}})];
        omit_native_request_source(&mut typed);
        assert!(assert_no_invoice(&json!(typed), "typed request").is_err());
    }
}
