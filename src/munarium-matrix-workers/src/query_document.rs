// SPDX-License-Identifier: Apache-2.0
//! Prepare a query-document section for the ordinary Mode B execution path.

use munarium_matrix_core::{ColumnType, Refusal};
use munarium_matrix_types::assets::{
    QueryDocumentBinding, QueryDocumentDoc, QueryDocumentSectionSpec,
};
use munarium_matrix_types::contract::{
    AuthorizationSnapshot, IntentKind, IntentLimits, QueryIntent, SealPolicy, TypedValueDto,
};
use munarium_matrix_types::QueryContractDoc;
use std::collections::BTreeMap;

/// Resolve exactly the named class; a source-native fallback is not an
/// explicit declaration and must never authorize document publication.
pub fn select_source_class(
    authorization: &munarium_matrix_types::assets::AuthorizationSpec,
    name: &str,
    document: &munarium_matrix_types::assets::QueryDocumentClass,
    session: &AuthorizationSnapshot,
) -> Result<crate::ResolvedClass, Refusal> {
    if !authorization.classes.iter().any(|class| class.name == name) {
        return Err(Refusal::policy_delegation_unavailable(
            "query-document source class must be explicitly declared",
        ));
    }
    let class = crate::resolve_classes(authorization)?
        .into_iter()
        .find(|class| class.name == name)
        .ok_or_else(|| {
            Refusal::policy_delegation_unavailable("query-document source class cannot be resolved")
        })?;
    if !class
        .as_core()
        .dominated_by(document.access_level, &document.compartments)
        || !class
            .as_core()
            .dominated_by(session.access_level, &session.compartments)
    {
        return Err(Refusal::policy_denied(
            "query-document and caller classes must dominate the section source class",
        ));
    }
    Ok(class)
}

/// Prepare the reviewed contract and bindings for a particular UTC date.
/// The caller resolves the pinned contract and executes the resulting intent
/// through the server's budgeted Mode B path under the section's source class.
pub fn prepare_section(
    document: &QueryDocumentDoc,
    section: &QueryDocumentSectionSpec,
    contract: &QueryContractDoc,
    tenant: &str,
    slice: chrono::NaiveDate,
    run_date: chrono::NaiveDate,
) -> Result<QueryIntent, Refusal> {
    if !munarium_matrix_types::validate::is_valid(
        &munarium_matrix_types::validate::validate_query_document(document),
    ) {
        return Err(Refusal::invalid(
            "asset_invalid",
            "query-document declaration is invalid",
        ));
    }
    if !document
        .spec
        .sections
        .iter()
        .any(|candidate| candidate == section)
        || !document.spec.slices.dates.contains(&slice)
        || contract.metadata.asset_ref() != section.contract
    {
        return Err(Refusal::not_covered(
            "section, slice or pinned contract is not declared by the query document",
        ));
    }
    if slice > run_date {
        return Err(Refusal::invalid(
            "query_document_future_slice",
            "a query document cannot capture a future slice",
        ));
    }
    if slice < run_date
        && !contract
            .spec
            .history
            .as_ref()
            .is_some_and(|history| history.preserves_history)
    {
        return Err(Refusal::invalid(
            "query_document_history_required",
            "past slices require the contract to declare preserved history",
        ));
    }
    let mut parameters = BTreeMap::new();
    for (name, binding) in &section.parameters {
        let value = match binding {
            QueryDocumentBinding::Slice(binding) if binding.slice => {
                if !contract
                    .spec
                    .parameters
                    .get(name)
                    .is_some_and(|p| p.ty == ColumnType::Date)
                {
                    return Err(Refusal::not_covered(format!(
                        "slice binding '{name}' must name a declared date parameter"
                    )));
                }
                TypedValueDto {
                    ty: ColumnType::Date,
                    value: serde_json::Value::String(slice.to_string()),
                    scale: None,
                    element_type: None,
                }
            }
            QueryDocumentBinding::Slice(_) => {
                return Err(Refusal::invalid(
                    "asset_invalid",
                    "slice binding must be true",
                ))
            }
            QueryDocumentBinding::Literal(binding) => TypedValueDto {
                ty: binding.ty,
                value: binding.value.clone(),
                scale: binding.scale,
                element_type: binding.element_type,
            },
        };
        parameters.insert(name.clone(), value);
    }
    Ok(QueryIntent {
        contract_version: munarium_matrix_core::CONTRACT_VERSION.to_string(),
        kind: IntentKind::StructuredQuery,
        request_id: None,
        contract: Some(section.contract.clone()),
        semantic: None,
        parameters,
        authorization: AuthorizationSnapshot {
            tenant: tenant.to_string(),
            uid: None,
            access_level: document.spec.authorization_class.access_level,
            compartments: document.spec.authorization_class.compartments.clone(),
            session_id: None,
            runbook_ref: None,
        },
        limits: IntentLimits {
            max_rows: contract.spec.limits.max_rows,
            max_bytes: contract.spec.limits.max_bytes,
            max_cells: None,
        },
        deadline_at: None,
        freshness: None,
        seal: SealPolicy::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use munarium_matrix_types::Asset;

    #[test]
    fn joined_query_document_fixtures_validate() {
        for yaml in [
            include_str!("../../../fixtures/query-documents/source.yaml"),
            include_str!("../../../fixtures/query-documents/joined-contract.yaml"),
            include_str!("../../../fixtures/query-documents/events-contract.yaml"),
            include_str!("../../../fixtures/query-documents/document.yaml"),
        ] {
            let asset = munarium_matrix_types::parse_asset(yaml).unwrap();
            let findings = asset.validate();
            assert!(munarium_matrix_types::is_valid(&findings), "{findings:?}");
        }
    }

    fn inputs() -> (QueryDocumentDoc, QueryContractDoc) {
        let yaml = include_str!("../../../fixtures/assets/valid/query-document.yaml")
            .replace("open-opportunities@1", "open-pipeline-by-region@3")
            .replace("        region: { type: string, value: \"west\" }\n", "");
        let Asset::QueryDocument(doc) = munarium_matrix_types::parse_asset(&yaml).unwrap() else {
            panic!("document")
        };
        let Asset::QueryContract(contract) = munarium_matrix_types::parse_asset(include_str!(
            "../../../fixtures/assets/valid/contract.open-pipeline.yaml"
        ))
        .unwrap() else {
            panic!("contract")
        };
        (*doc, *contract)
    }

    #[test]
    fn binds_slice_and_contract_limits_through_the_mode_b_intent() {
        let (document, contract) = inputs();
        let slice = chrono::NaiveDate::from_ymd_opt(2026, 9, 30).unwrap();
        let intent = prepare_section(
            &document,
            &document.spec.sections[0],
            &contract,
            "tenant",
            slice,
            slice,
        )
        .unwrap();
        assert_eq!(
            intent.contract.as_deref(),
            Some("open-pipeline-by-region@3")
        );
        assert_eq!(intent.parameters["as_of"].ty, ColumnType::Date);
        assert_eq!(intent.parameters["as_of"].value, "2026-09-30");
        assert_eq!(intent.limits.max_rows, contract.spec.limits.max_rows);
        assert!(intent.seal.required);
        assert_eq!(intent.authorization.access_level, 2);
        assert_eq!(intent.authorization.compartments, ["sales"]);
        assert!(munarium_matrix_adapter::bind_parameters(
            &contract.spec.parameters,
            &intent.parameters,
            &BTreeMap::new()
        )
        .is_ok());
    }

    #[test]
    fn refuses_backfill_without_history_and_future_slices_even_with_history() {
        let (document, mut contract) = inputs();
        let first = chrono::NaiveDate::from_ymd_opt(2026, 9, 30).unwrap();
        let second = chrono::NaiveDate::from_ymd_opt(2026, 10, 31).unwrap();
        assert_eq!(
            prepare_section(
                &document,
                &document.spec.sections[0],
                &contract,
                "tenant",
                first,
                second
            )
            .unwrap_err()
            .code,
            "query_document_history_required"
        );
        contract.spec.history = Some(munarium_matrix_types::assets::QueryHistorySpec {
            preserves_history: true,
            effective_time_field: Some("effective_at".into()),
        });
        assert!(prepare_section(
            &document,
            &document.spec.sections[0],
            &contract,
            "tenant",
            first,
            second
        )
        .is_ok());
        assert_eq!(
            prepare_section(
                &document,
                &document.spec.sections[0],
                &contract,
                "tenant",
                second,
                first
            )
            .unwrap_err()
            .code,
            "query_document_future_slice"
        );
    }

    #[test]
    fn refuses_unlisted_slice_or_wrong_contract() {
        let (document, mut contract) = inputs();
        let date = chrono::NaiveDate::from_ymd_opt(2026, 9, 30).unwrap();
        let unlisted = date.pred_opt().unwrap();
        assert_eq!(
            prepare_section(
                &document,
                &document.spec.sections[0],
                &contract,
                "tenant",
                unlisted,
                date
            )
            .unwrap_err()
            .code,
            "not_covered"
        );
        contract.metadata.version += 1;
        assert_eq!(
            prepare_section(
                &document,
                &document.spec.sections[0],
                &contract,
                "tenant",
                date,
                date
            )
            .unwrap_err()
            .code,
            "not_covered"
        );
    }

    #[test]
    fn source_class_must_be_explicit_and_dominated() {
        let (document, contract) = inputs();
        let date = chrono::NaiveDate::from_ymd_opt(2026, 9, 30).unwrap();
        let intent = prepare_section(
            &document,
            &document.spec.sections[0],
            &contract,
            "tenant",
            date,
            date,
        )
        .unwrap();
        let mut auth = munarium_matrix_types::assets::AuthorizationSpec::default();
        assert_eq!(
            select_source_class(
                &auth,
                "source-native",
                &document.spec.authorization_class,
                &intent.authorization
            )
            .unwrap_err()
            .code,
            "policy_delegation_unavailable"
        );
        auth.classes
            .push(munarium_matrix_types::assets::AuthorizationClassSpec {
                name: "sales".into(),
                access_level: 2,
                compartments: vec!["sales".into()],
                credential_ref: None,
            });
        assert_eq!(
            select_source_class(
                &auth,
                "sales",
                &document.spec.authorization_class,
                &intent.authorization
            )
            .unwrap()
            .name,
            "sales"
        );
        let mut restricted = document.spec.authorization_class.clone();
        restricted.compartments.clear();
        assert_eq!(
            select_source_class(&auth, "sales", &restricted, &intent.authorization)
                .unwrap_err()
                .code,
            "policy_denied"
        );
        let mut session = intent.authorization.clone();
        session.access_level = 1;
        assert_eq!(
            select_source_class(&auth, "sales", &document.spec.authorization_class, &session)
                .unwrap_err()
                .code,
            "policy_denied"
        );
    }
}
