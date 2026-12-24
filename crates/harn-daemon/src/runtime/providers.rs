//! Provider instance management, health probing, and quota refresh orchestration.

use super::DaemonRuntime;
use super::health_cache::{ProbeCacheKey, ProbeFlightToken};
use super::mapping::{
    managed_home, map_create_error, map_driver_error, map_provider_error, map_store_error,
    path_to_utf8, provider_to_dto, resolve_optional_label,
};
use super::quotas::QuotaCommitOrder;
use crate::ids::{next_provider_instance_id, now_unix_ms};
use harn_agent::{DriverInstanceProfile, DriverProbeSpec};
use harn_protocol::{
    CatalogChangedNotification, DriverKind, HomeIsolation, ModelProbeSupport, ProbeFreshness,
    ProviderAddInstanceParams, ProviderHealthStatus, ProviderInstance, ProviderInstanceHealth,
    ProviderInstanceId, ProviderProbeHealthParams, ProviderQuota, ProviderRefreshQuotaParams,
    ProviderRemovalImpact, ProviderRemovalImpactParams, ProviderRemoveInstanceParams,
    ProviderRemoveInstanceResult, ProviderSettings, ProviderUpdateInstanceParams, QuotaSnapshot,
    RpcErrorKind, RpcErrorObject, SystemPromptSupport, driver_descriptor,
};
use harn_store::{NewProviderInstance, ProviderInstanceRecord, StoreError, UpdateProviderInstance};
use std::sync::Arc;

fn normalize(
    kind: DriverKind,
    settings: ProviderSettings,
) -> Result<ProviderSettings, RpcErrorObject> {
    let label = resolve_optional_label(Some(&settings.label)).ok_or_else(|| {
        RpcErrorObject::invalid_params("provider instance label must not be empty")
    })?;
    let system_prompt = resolve_optional_label(settings.system_prompt.as_deref());
    if system_prompt.is_some()
        && driver_descriptor(kind).system_prompt == SystemPromptSupport::Unsupported
    {
        return Err(RpcErrorObject::invalid_params(
            "provider instance does not support additional system instructions",
        ));
    }
    Ok(ProviderSettings {
        label,
        system_prompt,
        worker_access: settings.worker_access,
    })
}

impl DaemonRuntime {
    /// Checks registered executables independently of configured accounts.
    pub(crate) async fn provider_discover_drivers(
        &self,
    ) -> Result<Vec<harn_protocol::DriverDiscovery>, RpcErrorObject> {
        Ok(harn_agent::discover_drivers(|kind| self.drivers.get(kind)).await)
    }

    /// Lists accounts with their resolved credential locations.
    pub(crate) async fn provider_list_instances(
        &self,
    ) -> Result<Vec<ProviderInstance>, RpcErrorObject> {
        Ok(self
            .store
            .list_provider_instances()
            .await
            .map_err(|e| map_store_error(&e))?
            .into_iter()
            .map(|r| provider_to_dto(r, &self.account_homes))
            .collect())
    }

    /// Allocates credentials and publishes configuration and initial quota together.
    pub(crate) async fn provider_add_instance(
        self: &Arc<Self>,
        params: ProviderAddInstanceParams,
    ) -> Result<ProviderInstance, RpcErrorObject> {
        let ProviderSettings {
            label,
            system_prompt,
            worker_access,
        } = normalize(params.driver_kind, params.settings)?;
        let driver_kind = params.driver_kind;
        let isolation = params.isolation;

        self.run_owned(move |runtime| async move {
            let catalog = runtime.lock_catalog_mutation().await;
            let existing = runtime
                .store
                .list_provider_instances()
                .await
                .map_err(|err| map_store_error(&err))?;
            if isolation == HomeIsolation::HostDefault
                && existing.iter().any(|inst| {
                    inst.driver_kind == driver_kind && inst.isolation == HomeIsolation::HostDefault
                })
            {
                return Err(RpcErrorObject::invalid_params(format!(
                    "a host default login for `{driver_kind}` already exists"
                )));
            }
            if existing.iter().any(|inst| {
                inst.driver_kind == driver_kind && inst.label.eq_ignore_ascii_case(&label)
            }) {
                return Err(RpcErrorObject::invalid_params(format!(
                    "a `{driver_kind}` provider instance labeled `{label}` already exists"
                )));
            }

            let instance_id = next_provider_instance_id();
            let allocated = if isolation == HomeIsolation::Managed {
                let path = runtime
                    .account_homes
                    .resolve_home_dir(&instance_id)
                    .map_err(|e| RpcErrorObject::internal_error(e.to_string()))?;
                path_to_utf8(&path, "managed account home")?;
                Some(
                    runtime
                        .account_homes
                        .create_home_dir(&instance_id)
                        .map_err(|e| RpcErrorObject::internal_error(e.to_string()))?,
                )
            } else {
                None
            };
            let record = match runtime
                .store
                .create_provider_instance(NewProviderInstance {
                    id: instance_id.clone(),
                    driver_kind,
                    label,
                    isolation,
                    system_prompt,
                    worker_access,
                    created_at_ms: now_unix_ms(),
                })
                .await
            {
                Ok(record) => record,
                Err(err) => {
                    if let Some(path) = allocated
                        && let Err(clean_err) = std::fs::remove_dir(path)
                    {
                        tracing::warn!(
                            instance_id = %instance_id,
                            error = %clean_err,
                            "failed to remove isolated account home after create failure"
                        );
                    }
                    return Err(map_create_error(&err, "provider_instance"));
                }
            };

            runtime.quotas.register(instance_id, driver_kind);

            let instance = provider_to_dto(record, &runtime.account_homes);
            catalog.publish_catalog_changed(CatalogChangedNotification::ProviderInstanceUpserted {
                instance: instance.clone(),
            });
            catalog.publish_quota_updated(
                runtime
                    .quotas
                    .current(&instance.id)
                    .expect("newly registered account has a quota projection"),
            );
            Ok(instance)
        })
        .await
    }

    /// Deletes an unreferenced account while retaining its credentials.
    pub(crate) async fn provider_remove_instance(
        self: &Arc<Self>,
        params: ProviderRemoveInstanceParams,
    ) -> Result<ProviderRemoveInstanceResult, RpcErrorObject> {
        let instance_id = params.instance_id;
        self.run_owned(move |runtime| async move {
            let mut tickets = runtime.quotas.lock_updates().await;
            let catalog = runtime.lock_catalog_mutation().await;
            let record = runtime.provider_record(&instance_id).await?;
            let retained_home = managed_home(&runtime.account_homes, &record)
                .map(|path| path.display().to_string());
            runtime
                .store
                .delete_provider_instance(&instance_id, params.expected_revision)
                .await
                .map_err(|err| match err {
                    StoreError::ConstraintViolation { .. } => RpcErrorObject::from_kind(
                        RpcErrorKind::InvalidStateTransition,
                        "cannot remove provider instance while threads still reference it; delete those threads first",
                    ),
                    other => map_provider_error(&other, &runtime.account_homes),
                })?;
            runtime.health_cache.invalidate_instance(&instance_id);
            runtime.quotas.unregister(&instance_id);
            catalog.publish_catalog_changed(CatalogChangedNotification::ProviderInstanceRemoved {
                instance_id: instance_id.clone(),
            });
            drop(catalog);
            tickets.remove(&instance_id);

            Ok(ProviderRemoveInstanceResult { instance_id, retained_home })
        })
        .await
    }

    pub(super) fn instance_profile(
        &self,
        instance: &ProviderInstanceRecord,
    ) -> Result<DriverInstanceProfile, RpcErrorObject> {
        let driver = self.drivers.get(instance.driver_kind).ok_or_else(|| {
            RpcErrorObject::from_kind(
                RpcErrorKind::DriverUnavailable { install_hint: None },
                format!(
                    "agent driver `{}` is not registered in harnd",
                    instance.driver_kind
                ),
            )
        })?;
        Ok(driver.instance_profile())
    }

    /// Lists blocking threads and the directory retained on removal.
    pub(crate) async fn provider_removal_impact(
        &self,
        params: ProviderRemovalImpactParams,
    ) -> Result<ProviderRemovalImpact, RpcErrorObject> {
        let instance_id = params.instance_id;
        let record = self.provider_record(&instance_id).await?;
        let referencing_threads = self
            .store
            .list_provider_referencing_threads(&instance_id)
            .await
            .map_err(|e| map_store_error(&e))?;
        Ok(ProviderRemovalImpact {
            instance_id,
            revision: record.revision,
            retained_home: managed_home(&self.account_homes, &record)
                .map(|p| p.display().to_string()),
            referencing_threads,
        })
    }

    /// Publishes a revision only when normalized settings change.
    pub(crate) async fn provider_update_instance(
        self: &Arc<Self>,
        params: ProviderUpdateInstanceParams,
    ) -> Result<ProviderInstance, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            let catalog = runtime.lock_catalog_mutation().await;
            let account = runtime.provider_record(&params.instance_id).await?;
            let settings = normalize(account.driver_kind, params.settings)?;
            let record = runtime
                .store
                .update_provider_instance(UpdateProviderInstance {
                    instance_id: params.instance_id,
                    expected_revision: params.expected_revision,
                    label: settings.label,
                    system_prompt: settings.system_prompt,
                    worker_access: settings.worker_access,
                    updated_at_ms: now_unix_ms(),
                })
                .await
                .map_err(|e| map_provider_error(&e, &runtime.account_homes))?;
            let instance = provider_to_dto(record, &runtime.account_homes);
            if instance.revision != params.expected_revision {
                runtime.health_cache.invalidate_instance(&instance.id);
                catalog.publish_catalog_changed(
                    CatalogChangedNotification::ProviderInstanceUpserted {
                        instance: instance.clone(),
                    },
                );
            }
            Ok(instance)
        })
        .await
    }

    /// Probes a single revision and optional model.
    pub(crate) async fn provider_probe_health(
        self: &Arc<Self>,
        params: ProviderProbeHealthParams,
    ) -> Result<ProviderInstanceHealth, RpcErrorObject> {
        let inst = self.provider_record(&params.instance_id).await?;
        if params.model_id.is_some()
            && driver_descriptor(inst.driver_kind).model_probe != ModelProbeSupport::PerModel
        {
            return Err(RpcErrorObject::invalid_params(
                "model_id requires a provider that supports model-scoped probes",
            ));
        }
        let health = self
            .probe_single_instance(&inst, params.model_id, params.freshness)
            .await;
        Ok(ProviderInstanceHealth {
            instance_id: inst.id,
            health,
        })
    }

    /// Coalesces expendable health probes and admits only the resulting quota write.
    pub(super) async fn probe_single_instance(
        self: &Arc<Self>,
        inst: &ProviderInstanceRecord,
        model_id: Option<String>,
        freshness: ProbeFreshness,
    ) -> ProviderHealthStatus {
        let key = ProbeCacheKey {
            revision: inst.revision,
            instance_id: inst.id.clone(),
            model_id: model_id.clone(),
        };
        let runtime = Arc::clone(self);
        let inst_owned = inst.clone();
        self.health_cache
            .probe_or_get(key, freshness, move |flight| async move {
                let quota_ticket = runtime.quotas.allocate_ticket();
                let (status, quota) = runtime
                    .execute_live_health_probe(&inst_owned, model_id)
                    .await;
                if let Some(snapshot) = quota
                    && let Err(error) = runtime
                        .record_requested_quota(&inst_owned, snapshot, quota_ticket, Some(&flight))
                        .await
                {
                    return ProviderHealthStatus::Unavailable { error };
                }
                status
            })
            .await
    }

    async fn record_requested_quota(
        self: &Arc<Self>,
        instance: &ProviderInstanceRecord,
        snapshot: QuotaSnapshot,
        ticket: u64,
        flight: Option<&ProbeFlightToken>,
    ) -> Result<(), RpcErrorObject> {
        let id = instance.id.clone();
        let kind = instance.driver_kind;
        let flight = flight.cloned();
        self.run_owned(move |runtime| async move {
            runtime
                .quotas
                .record(
                    runtime.store(),
                    &runtime.projections,
                    &id,
                    kind,
                    snapshot,
                    QuotaCommitOrder::RequestTicket {
                        ticket,
                        flight: flight.as_ref(),
                    },
                )
                .await
                .map_err(|e| {
                    let error = map_store_error(&e);
                    runtime.shutdown_on_store_error(e);
                    error
                })
        })
        .await
    }

    async fn execute_live_health_probe(
        &self,
        inst: &ProviderInstanceRecord,
        model_id: Option<String>,
    ) -> (ProviderHealthStatus, Option<QuotaSnapshot>) {
        let Some(driver) = self.drivers.get(inst.driver_kind) else {
            return (
                ProviderHealthStatus::Unavailable {
                    error: RpcErrorObject::from_kind(
                        RpcErrorKind::DriverUnavailable { install_hint: None },
                        format!(
                            "agent driver `{}` is not registered in harnd",
                            inst.driver_kind
                        ),
                    ),
                },
                None,
            );
        };

        let spec = DriverProbeSpec {
            isolated_home_dir: managed_home(&self.account_homes, inst),
            model_id,
        };
        match driver.probe_health(spec).await {
            Ok(probe) => (
                ProviderHealthStatus::Healthy {
                    cli_version: probe.cli_version,
                    supports_system_prompt_append: probe.supports_system_prompt_append,
                    tier: probe.tier,
                    auth: probe.auth,
                    models: probe.models,
                    allowed_permission_modes: probe.allowed_permission_modes,
                    default_permission_mode: probe.default_permission_mode,
                },
                probe.quota,
            ),
            Err(err) => (
                ProviderHealthStatus::Unavailable {
                    error: map_driver_error(&err),
                },
                None,
            ),
        }
    }

    /// Fetches a fresh report and returns the latest accepted projection.
    pub(crate) async fn provider_refresh_quota(
        self: &Arc<Self>,
        params: ProviderRefreshQuotaParams,
    ) -> Result<ProviderQuota, RpcErrorObject> {
        let inst = self.provider_record(&params.instance_id).await?;
        let driver = self.drivers.get(inst.driver_kind).ok_or_else(|| {
            RpcErrorObject::from_kind(
                RpcErrorKind::DriverUnavailable { install_hint: None },
                format!(
                    "agent driver `{}` is not registered in harnd",
                    inst.driver_kind
                ),
            )
        })?;
        let ticket = self.quotas.allocate_ticket();
        let spec = DriverProbeSpec {
            isolated_home_dir: managed_home(&self.account_homes, &inst),
            model_id: None,
        };
        if let Some(snapshot) = driver
            .refresh_quota(spec)
            .await
            .map_err(|e| map_driver_error(&e))?
        {
            self.record_requested_quota(&inst, snapshot, ticket, None)
                .await?;
        }
        self.quotas.current(&inst.id).ok_or_else(|| {
            RpcErrorObject::from_kind(RpcErrorKind::NotFound, "provider account was removed")
        })
    }

    /// Loads an account or reports a missing provider to the caller.
    pub(super) async fn provider_record(
        &self,
        id: &ProviderInstanceId,
    ) -> Result<ProviderInstanceRecord, RpcErrorObject> {
        self.store
            .get_provider_instance(id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!("provider_instance not found: {id}"),
                )
            })
    }
}
