// SPDX-License-Identifier: Apache-2.0
use munarium_matrix_adapter::{BoundParameters, ReadMode, SourceAdapter};
use munarium_matrix_adapter_cosmos::CosmosAdapter;

// The production adapter keeps query contracts disabled until history and
// grouped-query handling are ready. This wrapper exercises the real worker
// and sealer without advertising that unfinished capability.
pub struct QueryTestAdapter(pub CosmosAdapter);

#[async_trait::async_trait]
impl SourceAdapter for QueryTestAdapter {
    fn kind(&self) -> &'static str {
        self.0.kind()
    }
    fn adapter_version(&self) -> &'static str {
        self.0.adapter_version()
    }
    fn capabilities(&self) -> munarium_matrix_adapter::Capabilities {
        let mut capabilities = self.0.capabilities();
        capabilities.query_contracts = true;
        capabilities.dialect = Some("cosmos".into());
        capabilities
    }
    async fn probe(&self) -> munarium_matrix_adapter::Result<munarium_matrix_adapter::ProbeResult> {
        self.0.probe().await
    }
    async fn introspect(
        &self,
    ) -> munarium_matrix_adapter::Result<(
        munarium_matrix_adapter::RolePosture,
        munarium_matrix_adapter::SchemaFingerprint,
    )> {
        self.0.introspect().await
    }
    async fn read_batch(
        &self,
        entity: &str,
        projection: &[String],
        checkpoint: &munarium_matrix_core::checkpoint::Checkpoint,
        read: ReadMode<'_>,
        identity: &munarium_matrix_adapter::EffectiveIdentity,
        limits: munarium_matrix_adapter::Limits,
    ) -> munarium_matrix_adapter::Result<munarium_matrix_adapter::RecordBatch> {
        self.0
            .read_batch(entity, projection, checkpoint, read, identity, limits)
            .await
    }
    async fn execute(
        &self,
        statement: &str,
        parameters: &BoundParameters,
        identity: &munarium_matrix_adapter::EffectiveIdentity,
        limits: munarium_matrix_adapter::Limits,
    ) -> munarium_matrix_adapter::Result<munarium_matrix_adapter::ExecutedResult> {
        self.0
            .execute(statement, parameters, identity, limits)
            .await
    }
    async fn execute_with_schema(
        &self,
        statement: &str,
        parameters: &BoundParameters,
        identity: &munarium_matrix_adapter::EffectiveIdentity,
        limits: munarium_matrix_adapter::Limits,
        schema: &munarium_matrix_core::ResultSchema,
    ) -> munarium_matrix_adapter::Result<munarium_matrix_adapter::ExecutedResult> {
        self.0
            .execute_with_schema(statement, parameters, identity, limits, schema)
            .await
    }
}
