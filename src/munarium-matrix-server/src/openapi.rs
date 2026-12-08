// SPDX-License-Identifier: Apache-2.0
//! The OpenAPI document.
//!
//! Hand-assembled from the DTO schemas rather than derived by a macro over the
//! router: the router is role-dependent, and a spec that changes shape with
//! `MUNARIUM_MATRIX_ROLE` would make the CI drift check meaningless. This
//! function describes the FULL surface, which is what a client codes against.

use serde_json::json;

/// The component schemas, derived from the DTOs' `ToSchema` implementations.
///
/// Until 2026-08-29 `components` held only `securitySchemes`: this document
/// described paths and status codes and nothing about the bodies, while the
/// `ToSchema` derives sitting on every DTO went unused. A client could code
/// against the URLs and had to guess the rest.
fn schemas() -> serde_json::Value {
    use utoipa::PartialSchema;
    let mut map = serde_json::Map::new();
    macro_rules! put {
        ($($ty:ty),* $(,)?) => {
            $( map.insert(
                <$ty as utoipa::ToSchema>::name().to_string(),
                serde_json::to_value(<$ty as PartialSchema>::schema()).unwrap_or_default(),
            ); )*
        };
    }
    use munarium_matrix_types::dto::*;
    use munarium_matrix_types::validate::Finding;
    put!(
        ProbeResponse,
        IntrospectResponse,
        RolePostureReport,
        PostureCheck,
        TableInfo,
        ColumnInfo,
        ApplyResponse,
        ValidateResponse,
        AssetSummary,
        AssetListResponse,
        JobAccepted,
        DocumentSourceItemStatus,
        DocumentSkipStatus,
        DocumentSkipPage,
        PendingDocumentDenial,
        PendingDocumentDenials,
        JournalEntry,
        JournalListResponse,
        HealthDataResponse,
        VerifyResponse,
        SyncRunResponse,
        MappingRunResponse,
        VersionResponse,
        WhoAmIResponse,
        PromotionGates,
        PromotionStatus,
        GateHistory,
        GateHistoryEntry,
        RollbackResponse,
        PlannerAskRequest,
        PlannerAskResponse,
        Finding,
        QueueReport,
        QueueDepthRow,
        ActivityReport,
        ActivityRow,
        RefusalReport,
        RefusalCountRow,
        BudgetReport,
        BudgetLedgerRow,
        SyncRunsReport,
        SyncRunRow,
        CheckpointsReport,
        CheckpointRow,
        VerificationsReport,
        VerificationRow,
        DriftReport,
        DriftedAssetRow,
        JobListResponse,
        JobRow,
        EffectiveConfigResponse,
        EffectiveSetting,
        SecretReferenceStatus,
        AmbientCredential,
    );
    serde_json::Value::Object(map)
}

pub fn document() -> serde_json::Value {
    json!({
      "openapi": "3.1.0",
      "info": {
        "title": "munarium-matrix",
        "version": env!("CARGO_PKG_VERSION"),
        "description":
          "The structured-evidence plane. Registers formal data sources, materializes governed \
           record collections, executes verified query contracts, and seals typed evidence into \
           munarium-server. The cross-tree contract with the server is contract/ in iokaio/munarium-matrix."
      },
      "servers": [{ "url": "http://localhost:8180" }],
      "components": {
        "securitySchemes": {
          "bearer": { "type": "http", "scheme": "bearer" }
        },
        "schemas": schemas()
      },
      "security": [{ "bearer": [] }],
      "paths": {
        "/healthz": { "get": { "summary": "Liveness", "security": [], "responses": { "200": { "description": "alive" } } } },
        "/readyz":  { "get": { "summary": "Readiness (store probe; 503 while draining)", "security": [], "responses": { "200": { "description": "ready" }, "503": { "description": "not ready or draining" } } } },
        "/version": { "get": { "summary": "Build, role and contract version; from 1.6.0 the management capabilities this process serves and whether a Server is configured", "security": [], "responses": { "200": { "description": "version", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/VersionResponse" } } } } } } },
        "/openapi.json": { "get": { "summary": "This document", "security": [], "responses": { "200": { "description": "spec" } } } },
        "/docs": { "get": { "summary": "Human landing page", "security": [], "responses": { "200": { "description": "html" } } } },
        "/v1/whoami": { "get": {
          "summary": "What Matrix resolved for this caller: tenant, roles, and the verified operator when X-Munarium-Operator-Token was sent (any authenticated caller, every role)",
          "parameters": [
            { "name": "X-Munarium-Operator-Token", "in": "header", "required": false, "description": "An operator's OIDC ID token, beside the service bearer. Verified only when MUNARIUM_MATRIX_OPERATOR_AUTH=oidc.", "schema": { "type": "string" } },
            { "name": "X-Munarium-Console-Session", "in": "header", "required": false, "description": "Server's console session id in shared-credential mode. Unverified; recorded as via server-console-shared.", "schema": { "type": "string", "maxLength": 128 } }
          ],
          "responses": {
            "200": { "description": "the resolved caller", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/WhoAmIResponse" } } } },
            "400": { "description": "operator_auth_not_configured, or console_session_invalid" },
            "401": { "description": "the service token is missing or invalid, or operator_token_invalid" },
            "403": { "description": "operator_not_mapped, operator_groups_overage, operator_mapping_ambiguous or operator_tenant_mismatch" }
          }
        } },
        "/v1/reports/queues": { "get": { "summary": "Job counts by queue and state, with the oldest job's age (control role, mgmt)", "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/QueueReport" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/reports/activity": { "get": { "summary": "Journal rows by kind in a window, total and refused (control role, mgmt)", "parameters": [{ "name": "hours", "in": "query", "required": false, "description": "Window in hours, 1 to 720; default 24", "schema": { "type": "integer", "minimum": 1, "maximum": 720 } }], "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ActivityReport" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/reports/refusals": { "get": { "summary": "Refusals by code in a window, most frequent first, at most 25 (control role, mgmt)", "parameters": [{ "name": "hours", "in": "query", "required": false, "description": "Window in hours, 1 to 720; default 24", "schema": { "type": "integer", "minimum": 1, "maximum": 720 } }], "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/RefusalReport" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/reports/budgets": { "get": { "summary": "The budget ledger for the current hour window (control role, mgmt)", "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/BudgetReport" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/reports/sync-runs": { "get": { "summary": "Recent sync runs, newest first (control role, mgmt)", "parameters": [{ "name": "source", "in": "query", "required": false, "description": "Source name", "schema": { "type": "string" } }, { "name": "limit", "in": "query", "required": false, "schema": { "type": "integer", "minimum": 1, "maximum": 200, "default": 50 } }], "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/SyncRunsReport" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/reports/checkpoints": { "get": { "summary": "Stored sync checkpoints (control role, mgmt)", "parameters": [{ "name": "source", "in": "query", "required": false, "description": "Source name", "schema": { "type": "string" } }], "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/CheckpointsReport" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/reports/verifications": { "get": { "summary": "The latest verification per query contract, metric view and data view (control role, mgmt)", "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/VerificationsReport" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/reports/drift": { "get": { "summary": "Assets applied in place from an operator console and not applied again since (control role, mgmt)", "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/DriftReport" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/jobs": { "get": { "summary": "Sync, document, query-document and mapping jobs, newest first, one keyset page (control role, mgmt)", "parameters": [{ "name": "queue", "in": "query", "required": false, "schema": { "type": "string", "enum": ["sync", "reconcile"] } }, { "name": "kind", "in": "query", "required": false, "schema": { "type": "string", "enum": ["sync", "document", "query-document", "mapping"] } }, { "name": "state", "in": "query", "required": false, "schema": { "type": "string", "enum": ["queued", "running", "done", "failed", "refused"] } }, { "name": "source", "in": "query", "required": false, "description": "Source, document source, query document or mapping name, with or without @version", "schema": { "type": "string" } }, { "name": "cursor", "in": "query", "required": false, "description": "next_cursor from the previous page", "schema": { "type": "string" } }, { "name": "limit", "in": "query", "required": false, "schema": { "type": "integer", "minimum": 1, "maximum": 200, "default": 50 } }], "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/JobListResponse" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/v1/jobs/{id}": { "get": { "summary": "One job (control role, mgmt). Another tenant's job is the same 404 as a missing one.", "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }], "responses": { "200": { "description": "the job", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/JobRow" } } } }, "401": { "description": "no valid token" }, "403": { "description": "management role required" }, "404": { "description": "not found" } } } },
        "/v1/config/effective": { "get": { "summary": "Every setting with its value, default and source; secrets as present or absent only; secret references from this tenant's assets (control role, mgmt)", "responses": { "200": { "description": "the report", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/EffectiveConfigResponse" } } } }, "400": { "description": "management_parameter_invalid" }, "401": { "description": "no valid token" }, "403": { "description": "management role required" } } } },
        "/healthdata": { "get": { "summary": "Per-source health (control role)", "responses": { "200": { "description": "sources" } } } },
        // One path, one verb, because JSON-RPC puts the method in the body.
        // Describing the individual MCP methods here would be inventing an
        // OpenAPI shape for a protocol that already has its own schema, and
        // the two would drift; `tools/list` is the authoritative description
        // of what this server offers, and it is generated from the assets.
        "/mcp": { "post": { "summary": "MCP (JSON-RPC 2.0): initialize, ping, tools/list, tools/call — pre-declared tools only, no free SQL", "responses": { "200": { "description": "a JSON-RPC response; a refusal rides it as a tool error" } } } },
        "/v1/datasources/{name}/planner/ask": { "post": { "summary": "Ask a conversational planner (Genie) a question; assist returns admitted SQL to run through a contract, evaluation records and admits nothing", "responses": { "200": { "description": "the proposal, its pin, and whether the plan is pinned" }, "422": { "description": "no planner surface, or nothing to admit" } } } },
        "/v1/assets": { "post": { "summary": "Apply any asset kind (YAML; kind sniffed by parsing)", "responses": { "200": { "description": "applied" }, "422": { "description": "validation findings" } } } },
        "/v1/assets/validate": { "post": { "summary": "Validate without applying — the same validators mxctl uses", "responses": { "200": { "description": "findings" } } } },
        "/v1/document-sources": {
          "get": { "summary": "List document sources (control role)", "responses": { "200": { "description": "assets" } } },
          "post": { "summary": "Apply a document source (rw)", "responses": { "200": { "description": "applied" }, "422": { "description": "validation findings" } } }
        },
        "/v1/document-sources/{name}": {
          "parameters": [{ "name": "name", "in": "path", "required": true, "schema": { "type": "string" } }],
          "get": { "summary": "Read an applied document source (control role)", "responses": { "200": { "description": "asset YAML" }, "404": { "description": "not found" } } }
        },
        "/v1/document-sources/{name}/sync": {
          "parameters": [{ "name": "name", "in": "path", "required": true, "schema": { "type": "string" } }],
          "post": { "summary": "Enqueue document sync (rw)", "responses": { "202": { "description": "queued job id" }, "422": { "description": "connector unavailable in this build" } } }
        },
        "/v1/document-sources/{name}/status": {
          "get": { "summary": "Read a committed document upload and its Matrix provenance (mgmt)",
            "parameters": [
              { "name": "name", "in": "path", "required": true, "schema": { "type": "string" } },
              { "name": "itemId", "in": "query", "required": true, "schema": { "type": "string" } }
            ],
            "responses": { "200": { "description": "document upload status", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/DocumentSourceItemStatus" } } } }, "403": { "description": "management role required" }, "404": { "description": "document upload not found" } }
          }
        },
        "/v1/document-sources/{name}/skips": {
          "get": { "summary": "List current document-source skips (mgmt)",
            "parameters": [
              { "name": "name", "in": "path", "required": true, "schema": { "type": "string" } },
              { "name": "after", "in": "query", "required": false, "schema": { "type": "string" } },
              { "name": "limit", "in": "query", "required": false, "schema": { "type": "integer", "minimum": 1, "maximum": 100 } }
            ],
            "responses": { "200": { "description": "a page of skipped source items", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/DocumentSkipPage" } } } }, "403": { "description": "management role required" } }
          }
        },
        "/v1/document-sources/{name}/reset-pass": {
          "parameters": [{ "name": "name", "in": "path", "required": true, "schema": { "type": "string" } }],
          "post": { "summary": "Reset an active document enumeration pass (mgmt)", "responses": { "200": { "description": "asset reference and whether an active pass was reset" }, "403": { "description": "management role required" }, "404": { "description": "document source not found" } } }
        },
        "/v1/document-denials": {
          "get": { "summary": "List pending document denials (mgmt)",
            "parameters": [
              { "name": "after", "in": "query", "schema": { "type": "string" } },
              { "name": "limit", "in": "query", "schema": { "type": "integer", "minimum": 1, "maximum": 100 } }
            ],
            "responses": { "200": { "description": "pending denials", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/PendingDocumentDenials" } } } } }
          }
        },
        "/v1/document-denials/{id}/acknowledge": {
          "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }],
          "post": { "summary": "Acknowledge a document denial applied by the operator (mgmt)", "responses": { "200": { "description": "acknowledged" }, "404": { "description": "not found" } } }
        },
        "/v1/datasources": {
          "get": { "summary": "List data sources", "responses": { "200": { "description": "assets" } } },
          "post": { "summary": "Apply a DataSource", "responses": { "200": { "description": "applied" } } }
        },
        "/v1/datasources/{name}": { "get": { "summary": "The applied YAML, verbatim", "responses": { "200": { "description": "yaml" }, "404": { "description": "unknown" } } } },
        "/v1/contracts": {
          "get": { "summary": "List query contracts", "responses": { "200": { "description": "assets" } } },
          "post": { "summary": "Apply a QueryContract", "responses": { "200": { "description": "applied" } } }
        },
        "/v1/contracts/{name}": { "get": { "summary": "The applied YAML, verbatim", "responses": { "200": { "description": "yaml" } } } },
        "/v1/query-documents": {
          "get": { "summary": "List query documents", "responses": { "200": { "description": "assets" } } },
          "post": { "summary": "Apply a QueryDocument", "responses": { "200": { "description": "applied" } } }
        },
        "/v1/query-documents/{name}": { "get": { "summary": "The applied query-document YAML", "responses": { "200": { "description": "yaml" } } } },
        "/v1/query-documents/{name}/runs": { "post": { "summary": "Enqueue a query-document slice", "requestBody": { "required": true, "content": { "application/json": { "schema": { "type": "object", "required": ["slice"], "properties": { "slice": { "type": "string", "format": "date" } }, "additionalProperties": false } } } }, "responses": { "200": { "description": "queued job id" }, "400": { "description": "invalid slice or history declaration" } } } },
        "/v1/query-documents/{name}/slices": { "get": { "summary": "List declared slice and publication statuses", "responses": { "200": { "description": "slice statuses" } } } },
        "/v1/metricviews": {
          "get": { "summary": "List metric-view overlays", "responses": { "200": { "description": "assets" } } },
          "post": { "summary": "Apply a MetricView", "responses": { "200": { "description": "applied" } } }
        },
        "/v1/metricviews/{name}": { "get": { "summary": "The applied YAML, verbatim", "responses": { "200": { "description": "yaml" } } } },
        "/v1/dataviews": {
          "get": { "summary": "List native data views", "responses": { "200": { "description": "assets" } } },
          "post": { "summary": "Apply a DataView", "responses": { "200": { "description": "applied" } } }
        },
        "/v1/dataviews/{name}": { "get": { "summary": "The applied YAML, verbatim", "responses": { "200": { "description": "yaml" } } } },
        "/v1/mappings": {
          "get": { "summary": "List claim mappings", "responses": { "200": { "description": "assets" } } },
          "post": { "summary": "Apply a ClaimMapping", "responses": { "200": { "description": "applied" } } }
        },
        "/v1/mappings/{name}": { "get": { "summary": "The applied YAML, verbatim", "responses": { "200": { "description": "yaml" } } } },
        "/v1/journal": { "get": {
          "summary": "The authenticated tenant's journal (mgmt role on control and all)",
          "parameters": [
            { "name": "kind", "in": "query", "schema": { "type": "string" }, "description": "Exact journal kind." },
            { "name": "source", "in": "query", "schema": { "type": "string" }, "description": "Exact source name or document source reference." },
            { "name": "refusals", "in": "query", "schema": { "type": "boolean", "default": false }, "description": "Return only rows with a refusal code when true." },
            { "name": "limit", "in": "query", "schema": { "type": "integer", "minimum": 1, "maximum": 500, "default": 100 }, "description": "Page size. Values outside 1 to 500 are rejected." },
            { "name": "from", "in": "query", "schema": { "type": "string", "format": "date-time" }, "description": "Inclusive lower time bound at microsecond precision." },
            { "name": "to", "in": "query", "schema": { "type": "string", "format": "date-time" }, "description": "Inclusive upper time bound at microsecond precision." },
            { "name": "asset", "in": "query", "schema": { "type": "string" }, "description": "Exact recorded asset_ref, such as crm@1." },
            { "name": "request_id", "in": "query", "schema": { "type": "string" }, "description": "Exact request_id recorded from X-Munarium-Request-Id." },
            { "name": "cursor", "in": "query", "schema": { "type": "string" }, "description": "Opaque next_before returned by the preceding page with the same filters." }
          ],
          "responses": {
            "200": { "description": "Journal entries, newest first, with next_before when more entries match.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/JournalListResponse" } } } },
            "400": { "description": "Invalid filter or cursor (management_parameter_invalid)." },
            "401": { "description": "Missing or invalid credentials." },
            "403": { "description": "The caller lacks the mgmt role." }
          }
        } },
        "/v1/datasources/{name}/probe": { "post": { "summary": "Probe a source's reachability now (rw). A refusal is an ANSWER — reachable:false with a typed reason, not a 5xx.", "responses": { "200": { "description": "probe result", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ProbeResponse" } } } }, "404": { "description": "no such source" } } } },
        "/v1/datasources/{name}/introspect": { "post": { "summary": "Prove the role posture and read the schema (rw). Refuses a superuser, owner, or DML-holding role.", "parameters": [{ "name": "draft", "in": "query", "required": false, "description": "Set to contract to include editable QueryContract YAML in draft_contract_yaml.", "schema": { "type": "string", "example": "contract" } }], "responses": { "200": { "description": "posture and schema, with an optional contract draft", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/IntrospectResponse" } } } }, "403": { "description": "the role posture is not permitted" } } } },
        "/v1/datasources/{name}/sync": { "post": { "summary": "Enqueue a sync run, one job per authorization class (control role)", "responses": { "200": { "description": "queued job ids" }, "422": { "description": "the source declares no sync block" } } } },
        "/v1/mappings/{name}/run": { "post": { "summary": "Enqueue a reconcile pass (control role)", "responses": { "200": { "description": "queued job id" } } } },
        "/v1/contracts/{name}/execute": { "post": { "summary": "Execute a verified query contract against a QueryIntent (query role). Returns an EvidenceBlock, or a typed Refusal as problem+json.", "responses": { "200": { "description": "evidence block" }, "403": { "description": "the session dominates no authorization class, or the permitted classes tie at the highest access level (class_selection_ambiguous)" }, "422": { "description": "not covered: undeclared parameter, dialect or operation" }, "429": { "description": "budget exhausted" }, "503": { "description": "source unavailable" } } } },
        "/v1/mappings/{name}/promotion": { "get": { "summary": "Where a mapping stands against the promotion gates (control role)", "responses": { "200": { "description": "status" } } } },
        "/v1/mappings/{name}/gate-history": { "get": { "summary": "Gate values per run over time, against the CURRENT thresholds (control role).", "responses": { "200": { "description": "gate history", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/GateHistory" } } } } } } },
        "/v1/mappings/{name}/promote": { "post": { "summary": "Promote a mapping to authoritative under a recorded decision; every gate is checked here (control role, rw)", "responses": { "200": { "description": "promoted" }, "409": { "description": "already promoted" }, "422": { "description": "a gate did not clear; the refusal names it and the numbers" } } } },
        "/v1/mappings/{name}/demote": { "post": { "summary": "Stop a mapping writing canon, effective on the next poll (control role, rw)", "responses": { "200": { "description": "demoted" }, "422": { "description": "no active promotion" } } } },
        "/v1/mappings/{name}/rollback": { "post": { "summary": "Supersede every claim the mapping proposed with its prior value, under a decision; append-only (control role, rw)", "responses": { "200": { "description": "counts" } } } },
        "/v1/contracts/{name}/verify": { "post": { "summary": "Run the contract’s verified questions — its regression suite (query role)", "responses": { "200": { "description": "per-question outcomes; `failed` is non-zero when any moved" }, "403": { "description": "the source’s authorization classes tie at the highest access level (class_selection_ambiguous), or no class can be used" } } } },
        "/v1/metricviews/{name}/execute": { "post": { "summary": "Execute a `kind: semantic` QueryIntent against a metric view (query role): MEASURE() SQL compiled from the asset’s closed lists, gated on the fingerprint the last passing verify recorded. Returns an EvidenceBlock, or a typed Refusal as problem+json.", "responses": { "200": { "description": "evidence block" }, "403": { "description": "the session dominates no authorization class, or the permitted classes tie at the highest access level (class_selection_ambiguous)" }, "422": { "description": "metric_not_covered, or metric_view_changed / no passing verification on record" }, "429": { "description": "budget exhausted" }, "503": { "description": "source unavailable" } } } },
        "/v1/metricviews/{name}/verify": { "post": { "summary": "Run the metric view’s verified questions under the definition the source reports now, and record that definition’s fingerprint (rw)", "responses": { "200": { "description": "per-question outcomes plus `fingerprint`; `failed` is non-zero when any moved" }, "403": { "description": "the source’s authorization classes tie at the highest access level (class_selection_ambiguous), or no class can be used" } } } },
        "/v1/dataviews/{name}/execute": { "post": { "summary": "Execute a `kind: semantic` QueryIntent against a native data view (query role): the declared aggregates over one fact table, gated on the table definition’s verified fingerprint.", "responses": { "200": { "description": "evidence block" }, "403": { "description": "the session dominates no authorization class, or the permitted classes tie at the highest access level (class_selection_ambiguous)" }, "422": { "description": "metric_not_covered, or metric_view_changed / no passing verification on record" }, "429": { "description": "budget exhausted" }, "503": { "description": "source unavailable" } } } },
        "/v1/dataviews/{name}/verify": { "post": { "summary": "Run the data view’s verified questions and record the table definition’s fingerprint (rw)", "responses": { "200": { "description": "per-question outcomes plus `fingerprint`" }, "403": { "description": "the source’s authorization classes tie at the highest access level (class_selection_ambiguous), or no class can be used" } } } }
      }
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_document_is_valid_json_and_names_every_meta_route() {
        let d = super::document();
        for path in ["/healthz", "/readyz", "/version", "/openapi.json", "/docs"] {
            assert!(d["paths"][path].is_object(), "missing {path}");
        }
        // Meta routes are unauthenticated; the rest inherit the bearer scheme.
        assert_eq!(
            d["paths"]["/healthz"]["get"]["security"],
            serde_json::json!([])
        );
        assert!(d["paths"]["/v1/journal"]["get"]["security"].is_null());
    }

    #[test]
    fn journal_describes_filters_and_the_page_response() {
        let d = super::document();
        let get = &d["paths"]["/v1/journal"]["get"];
        let parameters = get["parameters"].as_array().unwrap();
        for name in [
            "kind",
            "source",
            "refusals",
            "limit",
            "from",
            "to",
            "asset",
            "request_id",
            "cursor",
        ] {
            assert!(parameters
                .iter()
                .any(|p| p["name"] == name && p["in"] == "query"));
        }
        assert_eq!(
            get["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/JournalListResponse"
        );
        let page = &d["components"]["schemas"]["JournalListResponse"]["properties"];
        assert_eq!(
            page["entries"]["items"]["$ref"],
            "#/components/schemas/JournalEntry"
        );
        assert!(page["next_before"].is_object());
    }

    #[test]
    fn the_document_describes_the_full_surface_not_one_roles_view() {
        // The spec is what a client codes against, so it must name every route
        // the product has — including the ones a given container 404s on.
        let d = super::document();
        for path in [
            "/v1/contracts/{name}/execute",
            "/v1/contracts/{name}/verify",
            "/v1/metricviews/{name}/execute",
            "/v1/metricviews/{name}/verify",
            "/v1/dataviews/{name}/execute",
            "/v1/dataviews/{name}/verify",
            "/v1/datasources/{name}/sync",
            "/v1/mappings/{name}/run",
        ] {
            assert!(
                d["paths"][path]["post"].is_object(),
                "the spec must describe {path} even though only one role serves it"
            );
        }
    }
}

#[cfg(test)]
mod drift {
    fn served_paths() -> Vec<String> {
        // The management reads are mounted from their own module by one
        // merge line in the router.
        [include_str!("rest.rs"), include_str!("management.rs")]
            .concat()
            .split(".route(")
            .skip(1)
            .filter_map(|args| args.trim_start().strip_prefix('"'))
            .filter_map(|path| path.split_once('"').map(|(path, _)| path.to_string()))
            .collect()
    }

    /// Every route the router serves is declared in the OpenAPI document, and
    /// every declared path is served.
    ///
    /// Matrix's CI checked only that the spec PARSED, so
    /// `/v1/mappings/{name}/gate-history` was routed, client-callable and
    /// undeclared for a whole phase, and `/docs` advertised four routes that
    /// answered 404. The server tree has had this check from the start; this is its
    /// twin.
    ///
    /// The router is read from the source rather than introspected, because
    /// axum's `Router` does not expose its paths and a role-dependent router
    /// cannot be walked without standing three of them up.
    #[test]
    fn every_served_route_is_declared_and_every_declared_route_is_served() {
        let served = served_paths();
        assert!(
            served.len() > 15,
            "the route scrape found only {} routes — the parser has drifted from rest.rs",
            served.len()
        );

        let doc = crate::openapi::document();
        let declared: Vec<String> = doc["paths"]
            .as_object()
            .expect("paths is an object")
            .keys()
            .cloned()
            .collect();

        // The ops plane (/metrics) lives on its own listener and is out of
        // this document by design.
        let undeclared: Vec<&String> = served.iter().filter(|r| !declared.contains(r)).collect();
        assert!(
            undeclared.is_empty(),
            "routes served but NOT in openapi.json: {undeclared:?}"
        );

        let unserved: Vec<&String> = declared
            .iter()
            .filter(|d| !served.contains(d) && !d.starts_with("/metrics"))
            .collect();
        assert!(
            unserved.is_empty(),
            "paths declared in openapi.json but NOT served: {unserved:?}"
        );
    }

    /// Every route `/docs` names is one the router actually serves.
    ///
    /// The page advertised `introspect`, `probe`, `/v1/syncs` and
    /// `/v1/reports/*` for months. Two of those now exist; the other two were
    /// never built, and a landing page that sends an operator to a 404 is
    /// worse than one that says less.
    #[test]
    fn the_docs_page_only_names_routes_that_answer() {
        let src = include_str!("rest.rs");
        let served = served_paths();

        // The page writes `/v1/datasources/{name}/introspect|probe|sync` as one
        // token; split the alternation back out before comparing.
        let page = src
            .split("<h1>munarium-matrix</h1>")
            .nth(1)
            .expect("the docs page is inline in this file");
        let page = &page[..page.find("</body>").expect("page end")];

        for raw in page.split("<code>").skip(1) {
            let token = &raw[..raw.find("</code>").expect("closing code tag")];
            if !token.starts_with("/v1/") {
                continue;
            }
            let (base, alts) = match token.rsplit_once('/') {
                Some((b, last)) if last.contains('|') => (b.to_string(), last.split('|').collect()),
                _ => (token.to_string(), vec![]),
            };
            let candidates: Vec<String> = if alts.is_empty() {
                vec![base]
            } else {
                alts.iter().map(|a| format!("{base}/{a}")).collect()
            };
            for c in candidates {
                assert!(
                    served.iter().any(|s| s == &c),
                    "/docs names `{c}`, which no route serves"
                );
            }
        }
    }
}
