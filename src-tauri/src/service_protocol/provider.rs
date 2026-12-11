//! The `generate` tool's real backend: a [`GenerationProvider`] that
//! speaks Molly service protocol v1 to a user-configured service.
//! Capabilities are fetched per run, routing follows
//! [`route_for`](super::route_for), the local job id is the
//! client-chosen remote id, and the residency planner is consulted
//! before the step (empty in version 1).

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use async_trait::async_trait;

use super::{route_for, MollyServiceClient, ProtocolError, Route, SubmitJobRequest};
use crate::models::{GenerationStep, NoopResidencyPlanner, ResidencyAction, ResidencyPlanner};
use crate::tools::stub::{
    GenerationError, GenerationProgress, GenerationProvider, GenerationRequest,
};

/// Wire a protocol client into the generate tool.
pub struct ProtocolGenerationProvider {
    client: MollyServiceClient,
    planner: Arc<dyn ResidencyPlanner>,
    profile_id: String,
}

impl ProtocolGenerationProvider {
    pub fn new(client: MollyServiceClient) -> Self {
        Self::with_planner(client, Arc::new(NoopResidencyPlanner), String::new())
    }

    pub fn with_planner(
        client: MollyServiceClient,
        planner: Arc<dyn ResidencyPlanner>,
        profile_id: String,
    ) -> Self {
        ProtocolGenerationProvider {
            client,
            planner,
            profile_id,
        }
    }
}

impl std::fmt::Debug for ProtocolGenerationProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProtocolGenerationProvider")
            .field("client", &self.client)
            .field("profile_id", &self.profile_id)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl GenerationProvider for ProtocolGenerationProvider {
    async fn generate_glb(
        &self,
        request: &GenerationRequest,
        cancelled: &AtomicBool,
        progress: &Arc<dyn Fn(GenerationProgress) + Send + Sync>,
        on_submission_unknown: &Arc<dyn Fn() + Send + Sync>,
        lease_check: &Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<Vec<u8>, GenerationError> {
        // Residency seam (section 7.3): asked before the step; the
        // version 1 planner always answers "do nothing".
        let _action: ResidencyAction = self.planner.plan(&GenerationStep {
            profile_id: self.profile_id.clone(),
            adapter: "protocol".to_string(),
            model_id: self.client.model().map(str::to_string),
            local: false,
        });

        if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(GenerationError::Cancelled);
        }

        let capabilities = self
            .client
            .capabilities()
            .await
            .map_err(|e| GenerationError::Message(e.to_string()))?;

        // An explicit output list that cannot produce GLB is a
        // definite no — reject before submitting. A service that
        // omits the list entirely is handled by the compatibility
        // policy the other way: omission is not an explicit
        // inability, so the job proceeds.
        if !capabilities.outputs.is_empty()
            && !capabilities.outputs.iter().any(|o| {
                o.trim().eq_ignore_ascii_case("glb")
                    || o.trim().eq_ignore_ascii_case("model/gltf-binary")
            })
        {
            return Err(GenerationError::Message(
                "That service doesn't make 3D models Molly can use. \
                 Connect a service that makes GLB models in Settings → Models."
                    .to_string(),
            ));
        }

        let has_text = request
            .prompt
            .as_deref()
            .map(|p| !p.trim().is_empty())
            .unwrap_or(false);
        let has_image = !request.image_base64.is_empty();
        let route = route_for(&capabilities, has_text, has_image)
            .map_err(|e| GenerationError::Message(e.to_string()))?;

        progress(GenerationProgress {
            stage: match route {
                Route::Text => "Sending your description to the service…".to_string(),
                Route::Image => "Sending your reference picture to the service…".to_string(),
            },
            percent: None,
        });

        let submit = SubmitJobRequest {
            id: request.external_job_id.clone(),
            prompt: match route {
                Route::Text => request.prompt.clone(),
                Route::Image => None,
            },
            images: match route {
                Route::Image => request.image_base64.clone(),
                Route::Text => Vec::new(),
            },
            params: request.params.clone(),
            // The client's configured model (from the profile)
            // rides along in submit_job when set.
            model: None,
        };

        self.client
            .submit_and_wait(
                &submit,
                cancelled,
                progress,
                Some(on_submission_unknown.as_ref()),
                Some(lease_check.as_ref()),
            )
            .await
            .map_err(|error| match error {
                ProtocolError::Cancelled => GenerationError::Cancelled,
                other => GenerationError::Message(other.to_string()),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testsupport::{MockMollyServer, MollyMode};

    fn noop_progress() -> Arc<dyn Fn(GenerationProgress) + Send + Sync> {
        Arc::new(|_| {})
    }

    #[tokio::test]
    async fn provider_routes_by_capabilities_to_image_only_service() {
        let server = MockMollyServer::start(MollyMode::ImageOnly).await;
        let client = MollyServiceClient::new(&server.base_url(), None)
            .expect("client")
            .with_poll_interval(std::time::Duration::from_millis(10));
        let provider = ProtocolGenerationProvider::new(client);
        let request = GenerationRequest {
            prompt: Some("a red wagon".to_string()),
            image_base64: vec!["QUJD".to_string()],
            external_job_id: "job-img".to_string(),
            params: serde_json::json!({}),
        };
        let cancelled = AtomicBool::new(false);
        let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let lease: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| true);
        let bytes = provider
            .generate_glb(&request, &cancelled, &noop_progress(), &hook, &lease)
            .await
            .expect("image route generates");
        assert!(bytes.starts_with(b"glTF"));
        let submitted = server.last_submission().await.expect("submission");
        assert_eq!(submitted["images"].as_array().expect("images").len(), 1);
        assert!(
            submitted["prompt"].is_null(),
            "image route sends no prompt: {submitted}"
        );
    }

    #[tokio::test]
    async fn provider_refuses_text_only_request_to_image_service() {
        let server = MockMollyServer::start(MollyMode::ImageOnly).await;
        let client = MollyServiceClient::new(&server.base_url(), None).expect("client");
        let provider = ProtocolGenerationProvider::new(client);
        let request = GenerationRequest {
            prompt: Some("a red wagon".to_string()),
            image_base64: Vec::new(),
            external_job_id: "job-txt".to_string(),
            params: serde_json::json!({}),
        };
        let cancelled = AtomicBool::new(false);
        let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let lease: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| true);
        let error = provider
            .generate_glb(&request, &cancelled, &noop_progress(), &hook, &lease)
            .await
            .expect_err("must refuse before submitting");
        assert!(error.to_string().contains("reference picture"));
        assert_eq!(server.submission_count().await, 0, "nothing was submitted");
    }

    #[tokio::test]
    async fn provider_rejects_explicit_non_glb_outputs_before_submitting() {
        let server = MockMollyServer::start(MollyMode::NoGlbOutput).await;
        let client = MollyServiceClient::new(&server.base_url(), None)
            .expect("client")
            .with_poll_interval(std::time::Duration::from_millis(10));
        let provider = ProtocolGenerationProvider::new(client);
        let request = GenerationRequest {
            prompt: Some("a red wagon".to_string()),
            image_base64: vec![],
            external_job_id: "job-noglb".to_string(),
            params: serde_json::json!({}),
        };
        let cancelled = AtomicBool::new(false);
        let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let lease: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| true);
        let error = provider
            .generate_glb(&request, &cancelled, &noop_progress(), &hook, &lease)
            .await
            .expect_err("explicit non-GLB outputs must be refused");
        assert!(
            error.to_string().contains("doesn't make 3D models"),
            "error: {error}"
        );
        assert_eq!(server.submission_count().await, 0, "nothing was submitted");
    }

    #[tokio::test]
    async fn provider_allows_omitted_output_list() {
        let server = MockMollyServer::start(MollyMode::OmittedOutputs).await;
        let client = MollyServiceClient::new(&server.base_url(), None)
            .expect("client")
            .with_poll_interval(std::time::Duration::from_millis(10));
        let provider = ProtocolGenerationProvider::new(client);
        let request = GenerationRequest {
            prompt: Some("a red wagon".to_string()),
            image_base64: vec![],
            external_job_id: "job-no-outputs".to_string(),
            params: serde_json::json!({}),
        };
        let cancelled = AtomicBool::new(false);
        let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let lease: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| true);
        let bytes = provider
            .generate_glb(&request, &cancelled, &noop_progress(), &hook, &lease)
            .await
            .expect("omitted outputs are not an explicit inability");
        assert!(bytes.starts_with(b"glTF"));
    }

    /// Records the model_id of every step it is asked to plan.
    struct RecordingPlanner(Arc<std::sync::Mutex<Vec<Option<String>>>>);

    impl ResidencyPlanner for RecordingPlanner {
        fn plan(&self, step: &GenerationStep) -> ResidencyAction {
            self.0.lock().expect("lock").push(step.model_id.clone());
            ResidencyAction::None
        }
    }

    #[tokio::test]
    async fn provider_passes_the_selected_model_to_planner_and_service() {
        let server = MockMollyServer::start(MollyMode::Normal).await;
        let client = MollyServiceClient::new(&server.base_url(), None)
            .expect("client")
            .with_model(Some("chosen-3d".to_string()))
            .with_poll_interval(std::time::Duration::from_millis(10));
        let planned: Arc<std::sync::Mutex<Vec<Option<String>>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let provider = ProtocolGenerationProvider::with_planner(
            client,
            Arc::new(RecordingPlanner(planned.clone())),
            "profile-1".to_string(),
        );
        let request = GenerationRequest {
            prompt: Some("a red wagon".to_string()),
            image_base64: vec![],
            external_job_id: "job-model".to_string(),
            params: serde_json::json!({}),
        };
        let cancelled = AtomicBool::new(false);
        let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let lease: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| true);
        let bytes = provider
            .generate_glb(&request, &cancelled, &noop_progress(), &hook, &lease)
            .await
            .expect("generates");
        assert!(bytes.starts_with(b"glTF"));
        assert_eq!(
            planned.lock().expect("lock").clone(),
            vec![Some("chosen-3d".to_string())],
            "residency planner sees the selected model"
        );
        let submitted = server.last_submission().await.expect("submission");
        assert_eq!(
            submitted["model"].as_str(),
            Some("chosen-3d"),
            "service receives the selected model: {submitted}"
        );
    }
}
