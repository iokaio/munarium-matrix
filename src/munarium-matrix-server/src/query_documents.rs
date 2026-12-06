// SPDX-License-Identifier: Apache-2.0
//! Execute the reviewed sections of one query-document slice.

use crate::state::{AppState, Caller};
use munarium_matrix_core::Refusal;
use munarium_matrix_types::assets::QueryDocumentDoc;
use munarium_matrix_types::contract::EvidenceBlock;
use std::sync::Arc;

/// The contract and its sealed result are kept together for rendering. A
/// section can be sealed without the document being published; a refusal in
/// any later section prevents the caller from publishing the whole document.
pub struct ExecutedSection {
    pub name: String,
    pub contract: munarium_matrix_types::QueryContractDoc,
    pub intent: munarium_matrix_types::contract::QueryIntent,
    pub traced: munarium_matrix_workers::query::Traced,
}

/// Resolve and validate all pinned contracts before executing any section.
/// The result is suitable for publication only if every section succeeds.
pub async fn execute_slice(
    state: &Arc<AppState>,
    caller: &Caller,
    document: &QueryDocumentDoc,
    slice: chrono::NaiveDate,
) -> Result<Vec<ExecutedSection>, Refusal> {
    caller
        .require_rw()
        .map_err(|_| Refusal::policy_denied("query-document execution requires a write role"))?;
    let run_date = chrono::Utc::now().date_naive();
    let mut prepared = Vec::with_capacity(document.spec.sections.len());
    for section in &document.spec.sections {
        let contract =
            crate::runtime::load_contract(state, &caller.tenant, &section.contract).await?;
        let intent = munarium_matrix_workers::query_document::prepare_section(
            document,
            section,
            &contract,
            &caller.tenant,
            slice,
            run_date,
        )?;
        prepared.push((section, contract, intent));
    }
    if prepared.is_empty() {
        return Err(Refusal::invalid(
            "asset_invalid",
            "query document has no sections",
        ));
    }
    let mut executed = Vec::with_capacity(prepared.len());
    for (section, contract, intent) in prepared {
        let traced = crate::execute::execute_document_section(
            state,
            caller,
            &section.contract,
            &intent,
            &section.source_class,
            &document.spec.authorization_class,
        )
        .await?;
        match &traced.block {
            EvidenceBlock::CompleteTable {
                evidence_id,
                manifest,
                truncated,
                ..
            } if !evidence_id.is_empty()
                && !truncated
                && !manifest.completeness.truncated
                && manifest.completeness.rows_excluded.unwrap_or(0) == 0
                && !traced.result.truncated
                && manifest.logical_result_hash
                    == munarium_matrix_core::logical_result_hash(&traced.result) => {}
            EvidenceBlock::CompleteTable {
                truncated,
                manifest,
                ..
            } if *truncated
                || manifest.completeness.truncated
                || manifest.completeness.rows_excluded.unwrap_or(0) > 0
                || traced.result.truncated =>
            {
                return Err(Refusal::result_truncated(
                    "query-document section is incomplete; no document was published",
                ));
            }
            _ => {
                return Err(Refusal::seal_failed(
                    "query-document section did not return matching sealed table evidence",
                ))
            }
        }
        executed.push(ExecutedSection {
            name: section.name.clone(),
            contract,
            intent,
            traced,
        });
    }
    Ok(executed)
}
