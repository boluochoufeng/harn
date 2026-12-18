//! Provider instance management, health probing, and quota refresh orchestration.

use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::join_all;
use harn_agent::{DriverInstanceProfile, DriverProbeSpec};
use harn_protocol::{
    CatalogChangedNotification, HomeIsolation, ProbeFreshness, ProviderAddInstanceParams,
    ProviderAddInstanceResult, ProviderHealthStatus, ProviderInstance, ProviderInstanceHealth,
    ProviderInstanceId, ProviderListInstancesResult, ProviderProbeHealthParams,
    ProviderProbeHealthResult, ProviderQuotaEntry, ProviderRefreshQuotaParams,
    ProviderRefreshQuotaResult, ProviderRemoveInstanceParams, ProviderRemoveInstanceResult,
    ProviderSetSystemPromptParams, QuotaSnapshot, RpcErrorKind, RpcErrorObject,
};
use harn_store::{NewProviderInstance, ProviderInstanceRecord, StoreError};

use super::DaemonRuntime;
use super::health_cache::ProbeCacheKey;
use super::mapping::{
    map_create_error, map_driver_error, map_store_error, parse_optional_quota, path_to_utf8,
    provider_to_dto, resolve_optional_label,
};
use super::quotas::QuotaCommitOrder;
use crate::ids::{next_provider_instance_id, now_unix_ms};

impl DaemonRuntime {
    pub(crate) async fn provider_list_instances(
        &self,
    ) -> Result<ProviderListInstancesResult, RpcErrorObject> {
        let records = self
            .store
            .list_provider_instances()
            .await
            .map_err(|err| map_store_error(&err))?;
        Ok(ProviderListInstancesResult {
            instances: records
                .into_iter()
                .map(|record| {
                    let availability = self.quotas.availability(&record.id);
                    provider_to_dto(record, availability)
                })
                .collect(),
        })
    }

    pub(crate) async fn provider_add_instance(
        self: &Arc<Self>,
        params: ProviderAddInstanceParams,
    ) -> Result<ProviderAddInstanceResult, RpcErrorObject> {
        let label = resolve_optional_label(Some(&params.label)).ok_or_else(|| {
            RpcErrorObject::invalid_params("provider instance label must not be empty")
        })?;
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
                && existing
                    .iter()
                    .any(|inst| inst.driver_kind == driver_kind && inst.isolated_home_dir.is_none())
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
            let isolated_home_dir = runtime
                .account_homes
                .prepare_isolation(&isolation, &instance_id)
                .map_err(|err| match &isolation {
                    HomeIsolation::Managed => RpcErrorObject::internal_error(format!(
                        "failed to allocate isolated account home: {err}"
                    )),
                    _ => RpcErrorObject::invalid_params(err.to_string()),
                })?
                .map(|dir| path_to_utf8(&dir, "isolated_home_dir"))
                .transpose()?;

            let record = match runtime
                .store
                .create_provider_instance(NewProviderInstance {
                    id: instance_id.clone(),
                    driver_kind,
                    label,
                    isolated_home_dir: isolated_home_dir.clone(),
                    created_at_ms: now_unix_ms(),
                })
                .await
            {
                Ok(record) => record,
                Err(err) => {
                    if isolated_home_dir.is_some()
                        && let Err(clean_err) = runtime.account_homes.remove_home_dir(&instance_id)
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

            let availability = runtime.quotas.availability(&record.id);
            let instance = provider_to_dto(record, availability);
            catalog.publish_catalog_changed(CatalogChangedNotification::ProviderInstanceUpserted {
                instance: instance.clone(),
            });
            Ok(ProviderAddInstanceResult { instance })
        })
        .await
    }

    pub(crate) async fn provider_remove_instance(
        self: &Arc<Self>,
        params: ProviderRemoveInstanceParams,
    ) -> Result<ProviderRemoveInstanceResult, RpcErrorObject> {
        let instance_id = params.instance_id;
        self.run_owned(move |runtime| async move {
            let catalog = runtime.lock_catalog_mutation().await;
            let record = runtime.provider_record(&instance_id).await?;
            runtime
                .store
                .delete_provider_instance(&instance_id)
                .await
                .map_err(|err| match err {
                    StoreError::ConstraintViolation { .. } => RpcErrorObject::from_kind(
                        RpcErrorKind::InvalidStateTransition,
                        "cannot remove provider instance while threads still reference it; delete those threads first",
                    ),
                    other => map_store_error(&other),
                })?;
            runtime.health_cache.invalidate_instance(&instance_id);
            runtime.quotas.unregister(&instance_id);
            catalog.publish_catalog_changed(CatalogChangedNotification::ProviderInstanceRemoved {
                instance_id: instance_id.clone(),
            });
            drop(catalog);
            runtime.quotas.forget_ticket(&instance_id).await;

            if let Some(ref home_dir) = record.isolated_home_dir
                && runtime
                    .account_homes
                    .resolve_home_dir(&instance_id)
                    .ok()
                    .is_some_and(|expected| expected.to_str() == Some(home_dir.as_str()))
                && let Err(err) = runtime.account_homes.remove_home_dir(&instance_id)
            {
                tracing::warn!(
                    instance_id = %instance_id,
                    home_dir,
                    error = %err,
                    "failed to remove managed isolated account home after deleting provider instance"
                );
            }

            Ok(ProviderRemoveInstanceResult { instance_id })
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

    pub(crate) async fn provider_set_system_prompt(
        self: &Arc<Self>,
        params: ProviderSetSystemPromptParams,
    ) -> Result<ProviderInstance, RpcErrorObject> {
        let mut instance = self.provider_record(&params.instance_id).await?;
        if !self
            .instance_profile(&instance)?
            .accepts_system_prompt_append
        {
            return Err(RpcErrorObject::invalid_params(
                "provider instance does not support additional system instructions",
            ));
        }
        instance.system_prompt_append =
            Some(params.system_prompt_append).filter(|s| !s.trim().is_empty());
        self.run_owned(move |runtime| async move {
            let catalog = runtime.lock_catalog_mutation().await;
            instance.updated_at_ms = now_unix_ms();
            runtime
                .store
                .set_provider_system_prompt(
                    &instance.id,
                    instance.system_prompt_append.clone(),
                    instance.updated_at_ms,
                )
                .await
                .map_err(|err| map_store_error(&err))?;
            catalog.publish_catalog_changed(
                CatalogChangedNotification::ProviderSystemPromptUpdated {
                    instance_id: instance.id.clone(),
                    system_prompt_append: instance.system_prompt_append.clone(),
                    updated_at_ms: instance.updated_at_ms,
                },
            );
            let availability = runtime.quotas.availability(&instance.id);
            Ok(provider_to_dto(instance, availability))
        })
        .await
    }

    pub(crate) async fn provider_probe_health(
        self: &Arc<Self>,
        params: ProviderProbeHealthParams,
    ) -> Result<ProviderProbeHealthResult, RpcErrorObject> {
        let targets = self
            .load_target_instances(params.instance_id.as_ref())
            .await?;
        if params.model_id.is_some()
            && (params.instance_id.is_none()
                || !self
                    .instance_profile(&targets[0])?
                    .supports_model_scoped_probe)
        {
            return Err(RpcErrorObject::invalid_params(
                "model_id requires a single provider that supports model-scoped probes",
            ));
        }

        let freshness = params.freshness;
        let model_id = params.model_id;
        let instances = join_all(targets.into_iter().map(|inst| {
            let model_id = model_id.clone();
            async move {
                let health = self.probe_single_instance(&inst, model_id, freshness).await;
                ProviderInstanceHealth {
                    instance_id: inst.id,
                    driver_kind: inst.driver_kind,
                    label: inst.label,
                    health,
                }
            }
        }))
        .await;

        Ok(ProviderProbeHealthResult { instances })
    }

    pub(super) async fn probe_single_instance(
        self: &Arc<Self>,
        inst: &ProviderInstanceRecord,
        model_id: Option<String>,
        freshness: ProbeFreshness,
    ) -> ProviderHealthStatus {
        let key = ProbeCacheKey {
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
                if let Some(snapshot) = quota {
                    let _ = runtime
                        .quotas
                        .record(
                            runtime.store(),
                            &runtime.projections,
                            &inst_owned.id,
                            inst_owned.driver_kind,
                            snapshot,
                            QuotaCommitOrder::RequestTicket {
                                ticket: quota_ticket,
                                flight: Some(&flight),
                            },
                        )
                        .await;
                }
                status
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
            isolated_home_dir: inst.isolated_home_dir.as_deref().map(PathBuf::from),
            model_id,
        };
        match driver.probe_health(spec).await {
            Ok(probe) => (
                ProviderHealthStatus::Healthy {
                    cli_version: probe.cli_version,
                    supports_system_prompt_append: probe.supports_system_prompt_append,
                    quota_support: probe.quota_support,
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

    pub(crate) async fn provider_refresh_quota(
        self: &Arc<Self>,
        params: ProviderRefreshQuotaParams,
    ) -> Result<ProviderRefreshQuotaResult, RpcErrorObject> {
        let explicit_target = params.instance_id.is_some();
        let targets = self
            .load_target_instances(params.instance_id.as_ref())
            .await?;
        let quotas = join_all(targets.into_iter().map(|inst| async move {
            let Some(driver) = self.drivers.get(inst.driver_kind) else {
                if explicit_target {
                    return Err(RpcErrorObject::from_kind(
                        RpcErrorKind::DriverUnavailable { install_hint: None },
                        format!(
                            "agent driver `{}` is not registered in harnd",
                            inst.driver_kind
                        ),
                    ));
                }
                return Ok(ProviderQuotaEntry {
                    quota_availability: self.quotas.availability(&inst.id),
                    refresh_error: Some(format!("Driver {} is unavailable", inst.driver_kind)),
                    instance_id: inst.id,
                    driver_kind: inst.driver_kind,
                    quota_snapshot: parse_optional_quota(inst.quota_snapshot_json.as_deref()),
                    updated_at_ms: inst.quota_updated_at_ms,
                });
            };

            let quota_ticket = self.quotas.allocate_ticket();
            let spec = DriverProbeSpec {
                isolated_home_dir: inst.isolated_home_dir.as_deref().map(PathBuf::from),
                model_id: None,
            };
            let quota = match driver.refresh_quota(spec).await {
                Ok(quota) => quota,
                Err(err) if explicit_target => return Err(map_driver_error(&err)),
                Err(err) => {
                    tracing::warn!(
                        instance_id = %inst.id,
                        driver_kind = %inst.driver_kind,
                        error = %err,
                        "failed to refresh quota for provider instance; falling back to cached snapshot"
                    );
                    return Ok(ProviderQuotaEntry {
                        quota_availability: self.quotas.availability(&inst.id),
                        refresh_error: Some(err.to_string()),
                        instance_id: inst.id,
                        driver_kind: inst.driver_kind,
                        quota_snapshot: parse_optional_quota(inst.quota_snapshot_json.as_deref()),
                        updated_at_ms: inst.quota_updated_at_ms,
                    });
                }
            };

            let (quota_snapshot, updated_at_ms) = if let Some(snapshot) = quota {
                let inst_id = inst.id.clone();
                let driver_kind = inst.driver_kind;
                match self
                    .run_owned(move |runtime| async move {
                        Ok(runtime
                            .quotas
                            .record(
                                runtime.store(),
                                &runtime.projections,
                                &inst_id,
                                driver_kind,
                                snapshot,
                                QuotaCommitOrder::RequestTicket {
                                    ticket: quota_ticket,
                                    flight: None,
                                },
                            )
                            .await)
                    })
                    .await?
                {
                    Some((effective_snapshot, recorded_at)) => {
                        (Some(effective_snapshot), Some(recorded_at))
                    }
                    None => (
                        parse_optional_quota(inst.quota_snapshot_json.as_deref()),
                        inst.quota_updated_at_ms,
                    ),
                }
            } else {
                (
                    parse_optional_quota(inst.quota_snapshot_json.as_deref()),
                    inst.quota_updated_at_ms,
                )
            };

            Ok(ProviderQuotaEntry {
                quota_availability: self.quotas.availability(&inst.id),
                refresh_error: None,
                instance_id: inst.id,
                driver_kind: inst.driver_kind,
                quota_snapshot,
                updated_at_ms,
            })
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;

        Ok(ProviderRefreshQuotaResult { quotas })
    }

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

    async fn load_target_instances(
        &self,
        instance_id: Option<&ProviderInstanceId>,
    ) -> Result<Vec<ProviderInstanceRecord>, RpcErrorObject> {
        if let Some(id) = instance_id {
            let record = self.provider_record(id).await?;
            Ok(vec![record])
        } else {
            self.store
                .list_provider_instances()
                .await
                .map_err(|err| map_store_error(&err))
        }
    }
}
