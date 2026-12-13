//! Test-only in-process mock servers (axum, MIT licensed), used by
//! the provider, protocol and adapter integration tests:
//!
//! - [`MockOpenAiServer`]: an OpenAI-compatible SSE chat endpoint
//!   and model list, with scripted failure modes.
//! - [`MockMollyServer`]: a Molly service protocol v1 server with
//!   scripted progress, unknown-submission, failing-get and
//!   image-only capabilities modes.
//! - [`MockComfyServer`]: a ComfyUI-shaped HTTP API (`/prompt`,
//!   `/history`, `/view`, `/interrupt`, `/queue`).
//!
//! Each binds `127.0.0.1:0` and serves until the test process ends.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Json;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::tools::stub::build_cube_glb;

async fn serve(router: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock server");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

// -- Mock OpenAI-compatible server -------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenAiMode {
    Normal,
    /// First chat POST answers 500; later ones stream normally.
    FailFirst500,
    /// Chat POST answers 401 with a body echoing the caller's key.
    UnauthorizedEchoKey,
    /// Tokens arrive slowly (drip) for cancellation tests.
    DripSlow,
    /// A longer slow drip, so streamed tokens pass the core output
    /// filter's holdback and reach the UI mid-stream (race tests).
    DripSlowLong,
    /// First chunk is delayed far beyond test idle timeouts.
    HangFirst,
    /// Streams tokens then ends HTTP without the [DONE] terminator.
    EofWithoutDone,
    /// Streams a function call instead of content.
    ToolCall,
    /// `/models` answers with ids only — no modality info at all,
    /// like a provider that never reports input types.
    ModelsWithoutModalities,
    /// `/images/generations` answers with a `b64_json` PNG.
    ImagesB64,
    /// `/images/generations` answers with a same-host `url` PNG.
    ImagesUrl,
    /// `/images/generations` answers with another host's `url`.
    ImagesOtherHost,
    /// `/images/generations` answers 401 echoing the caller's key.
    ImagesAuthFail,
    /// `/images/generations` answers 429.
    ImagesRateLimit,
    /// `/images/generations` answers 500.
    ImagesServerError,
}

pub struct MockOpenAiServer {
    base_url: String,
    state: Arc<OpenAiState>,
}

struct OpenAiState {
    mode: OpenAiMode,
    chat_requests: AtomicUsize,
    images_requests: AtomicUsize,
    last_authorization: Mutex<Option<String>>,
    last_body: Mutex<Option<Value>>,
    last_images_body: Mutex<Option<Value>>,
}

impl MockOpenAiServer {
    pub async fn start(mode: OpenAiMode) -> Self {
        let state = Arc::new(OpenAiState {
            mode,
            chat_requests: AtomicUsize::new(0),
            images_requests: AtomicUsize::new(0),
            last_authorization: Mutex::new(None),
            last_body: Mutex::new(None),
            last_images_body: Mutex::new(None),
        });
        let router = axum::Router::new()
            .route("/v1/chat/completions", post(openai_chat))
            .route("/v1/models", get(openai_models))
            .route("/v1/images/generations", post(openai_images))
            .route("/v1/images/result.png", get(openai_image_result))
            .with_state(state.clone());
        MockOpenAiServer {
            base_url: serve(router).await,
            state,
        }
    }

    pub fn base_url(&self) -> String {
        format!("{}/v1", self.base_url.trim_end_matches('/'))
    }

    pub async fn chat_request_count(&self) -> usize {
        self.state.chat_requests.load(Ordering::SeqCst)
    }

    pub async fn last_authorization(&self) -> Option<String> {
        self.state.last_authorization.lock().await.clone()
    }

    pub async fn last_request_body(&self) -> Option<Value> {
        self.state.last_body.lock().await.clone()
    }

    pub async fn images_request_count(&self) -> usize {
        self.state.images_requests.load(Ordering::SeqCst)
    }

    pub async fn last_images_body(&self) -> Option<Value> {
        self.state.last_images_body.lock().await.clone()
    }
}

fn sse_events(tokens: &[&str]) -> Vec<Result<Bytes, std::convert::Infallible>> {
    let mut events: Vec<Result<Bytes, std::convert::Infallible>> = tokens
        .iter()
        .map(|token| {
            let payload = json!({"choices": [{"delta": {"content": token}}]});
            Ok(Bytes::from(format!("data: {payload}\n\n")))
        })
        .collect();
    events.push(Ok(Bytes::from("data: [DONE]\n\n")));
    events
}

async fn openai_chat(
    State(state): State<Arc<OpenAiState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let count = state.chat_requests.fetch_add(1, Ordering::SeqCst) + 1;
    *state.last_authorization.lock().await = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    *state.last_body.lock().await = Some(body.clone());

    // Structured specialist calls (Milestone 3 roles) are answered
    // with valid JSON for the role that asked, whatever the chat
    // mode: the first, natural reply is what the mode scripts.
    if let Some(reply) = structured_role_reply(&body) {
        let stream = futures_util::stream::iter(sse_events(&[&reply]));
        return (
            [(header::CONTENT_TYPE, "text/event-stream")],
            Body::from_stream(stream),
        )
            .into_response();
    }

    match state.mode {
        OpenAiMode::FailFirst500 if count == 1 => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "boom"})),
        )
            .into_response(),
        OpenAiMode::UnauthorizedEchoKey => {
            let auth = headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string();
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": format!("bad key in {auth}")})),
            )
                .into_response()
        }
        OpenAiMode::ToolCall => {
            let events = vec![
                Ok::<Bytes, std::convert::Infallible>(Bytes::from(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":\
                     [{\"index\":0,\"id\":\"call_1\",\"function\":\
                     {\"name\":\"make_model\",\"arguments\":\"{\\\"prompt\\\":\"}}]}}]}\n\n",
                )),
                Ok(Bytes::from(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":\
                     [{\"index\":0,\"function\":{\"arguments\":\"\\\"a cup\\\"}\"}}]}}]}\n\n",
                )),
                Ok(Bytes::from("data: [DONE]\n\n")),
            ];
            let stream = futures_util::stream::iter(events);
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                Body::from_stream(stream),
            )
                .into_response()
        }
        OpenAiMode::DripSlow => {
            let stream = futures_util::stream::unfold(
                sse_events(&["Hello ", "slow ", "world."]),
                |mut rest| async {
                    if rest.is_empty() {
                        return None;
                    }
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    Some((rest.remove(0), rest))
                },
            );
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                Body::from_stream(stream),
            )
                .into_response()
        }
        OpenAiMode::DripSlowLong => {
            let stream = futures_util::stream::unfold(
                sse_events(&[
                    "Hello ", "from ", "Molly. ", "Here ", "is ", "your ", "reply ", "about ",
                    "that ", "chest. ",
                ]),
                |mut rest| async {
                    if rest.is_empty() {
                        return None;
                    }
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    Some((rest.remove(0), rest))
                },
            );
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                Body::from_stream(stream),
            )
                .into_response()
        }
        OpenAiMode::EofWithoutDone => {
            let events: Vec<Result<Bytes, std::convert::Infallible>> =
                ["Hello ", "from ", "Molly. "]
                    .iter()
                    .map(|token| {
                        let payload = json!({"choices": [{"delta": {"content": token}}]});
                        Ok(Bytes::from(format!("data: {payload}\n\n")))
                    })
                    .collect();
            let stream = futures_util::stream::iter(events);
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                Body::from_stream(stream),
            )
                .into_response()
        }
        OpenAiMode::HangFirst => {
            // One chunk, delayed far beyond any test idle timeout.
            let stream = futures_util::stream::once(async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok::<Bytes, std::convert::Infallible>(Bytes::from(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"late\"}}]}\n\n",
                ))
            });
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                Body::from_stream(stream),
            )
                .into_response()
        }
        _ => {
            let stream = futures_util::stream::iter(sse_events(&[
                "Hello ",
                "from ",
                "Molly. ",
                "All good.",
            ]));
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                Body::from_stream(stream),
            )
                .into_response()
        }
    }
}

/// Answers a structured role call by the shape it asked for. The
/// detection keys off the instruction wording in
/// `agents::roles`, mirroring what a real model would return.
fn structured_role_reply(body: &Value) -> Option<String> {
    let text = body.to_string();
    if !text.contains("Return only a JSON object") {
        return None;
    }
    if text.contains("imagePrompt") {
        Some(
            "{\"imagePrompt\": \"a reference picture of a worn treasure chest, three-quarter view\", \
             \"localizedEdit\": false}"
                .to_string(),
        )
    } else if text.contains("requestedTool") {
        Some(
            "{\"brief\": {\"title\": \"Worn treasure chest\", \"intendedUse\": \"mobile game\", \
             \"mustHaves\": [\"curved lid\", \"iron bands\"], \"preferences\": [], \
             \"style\": \"stylised\", \"materials\": [\"wood\", \"iron\"], \
             \"polygonTarget\": 5000}, \"requestedTool\": null}"
                .to_string(),
        )
    } else if text.contains("\"route\"") {
        Some(
            "{\"prompt\": \"a worn treasure chest with a curved lid and iron bands, stylised\", \
             \"route\": \"text\"}"
                .to_string(),
        )
    } else {
        None
    }
}

async fn openai_models(State(state): State<Arc<OpenAiState>>, headers: HeaderMap) -> Response {
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        *state.last_authorization.lock().await = Some(auth.to_string());
    }
    if state.mode == OpenAiMode::ModelsWithoutModalities {
        return Json(json!({
            "object": "list",
            "data": [
                {"id": "muse-ember-1.1", "object": "model"},
                {"id": "muse-spark-1.3", "object": "model"},
                {"id": "muse-wonder-1.0", "object": "model"},
                {"id": "example-embedding-model", "object": "model"},
                {"id": "example-chat-model", "object": "model"}
            ]
        }))
        .into_response();
    }
    Json(json!({
        "object": "list",
        "data": [
            {"id": "vision-a", "input_modalities": ["text", "image"]},
            {"id": "text-only-b", "input_modalities": ["text"]},
            {"id": "gpt-4o"}
        ]
    }))
    .into_response()
}

async fn openai_images(
    State(state): State<Arc<OpenAiState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    state.images_requests.fetch_add(1, Ordering::SeqCst);
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        *state.last_authorization.lock().await = Some(auth.to_string());
    }
    *state.last_images_body.lock().await = Some(body.clone());
    match state.mode {
        OpenAiMode::ImagesAuthFail => {
            let auth = headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string();
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": format!("bad key in {auth}")})),
            )
                .into_response()
        }
        OpenAiMode::ImagesRateLimit => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error": "slow down"})),
        )
            .into_response(),
        OpenAiMode::ImagesServerError => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "boom"})),
        )
            .into_response(),
        OpenAiMode::ImagesUrl => {
            let host = headers
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("127.0.0.1")
                .to_string();
            Json(json!({"data": [{"url": format!("http://{host}/v1/images/result.png")}]}))
                .into_response()
        }
        OpenAiMode::ImagesOtherHost => {
            Json(json!({"data": [{"url": "https://other.example/pic.png"}]})).into_response()
        }
        _ => {
            use base64::Engine as _;
            let b64 = base64::engine::general_purpose::STANDARD.encode(fixture_png_1x1());
            Json(json!({"data": [{"b64_json": b64}]})).into_response()
        }
    }
}

async fn openai_image_result() -> Response {
    (
        [(header::CONTENT_TYPE, "image/png")],
        Bytes::from(fixture_png_1x1()),
    )
        .into_response()
}

// -- Mock Molly protocol server ----------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MollyMode {
    /// Polls: running 50% once, then succeeded.
    Normal,
    /// First POST records the job but answers 500 (unknown outcome).
    UnknownSubmission,
    /// Every GET job answers 500.
    AlwaysFailGet,
    /// Job reports failed with an error echoing the caller's key.
    JobFails,
    /// Job stays running (for cancellation tests).
    SlowRunning,
    /// Capabilities: image input only.
    ImageOnly,
    /// Capabilities: no inputs reported.
    UnknownCapabilities,
    /// An image service: text in, image out, real progress, no
    /// region edits. Results are PNG bytes.
    ImageService,
    /// Capabilities explicitly list only non-GLB outputs.
    NoGlbOutput,
    /// Capabilities omit the output list entirely (empty).
    OmittedOutputs,
    /// POST answers 500 after recording; GET job also fails.
    UnknownSubmissionUnreachableGet,
    /// Result download is delayed (post-download cancellation tests).
    SlowResult,
    /// GET job answers an unrecognized status string.
    GarbageStatus,
    /// First POST answers a 307 redirect to the same endpoint.
    RedirectSubmit,
    /// Normal capabilities that also advertise a model list.
    WithModels,
}

#[derive(Debug, Clone)]
struct MockJob {
    polls: usize,
    cancelled: bool,
}

struct MollyState {
    mode: MollyMode,
    jobs: Mutex<HashMap<String, MockJob>>,
    submissions: AtomicUsize,
    get_jobs: AtomicUsize,
    deletes: AtomicUsize,
    last_submission: Mutex<Option<Value>>,
}

pub struct MockMollyServer {
    base_url: String,
    state: Arc<MollyState>,
}

impl MockMollyServer {
    pub async fn start(mode: MollyMode) -> Self {
        let state = Arc::new(MollyState {
            mode,
            jobs: Mutex::new(HashMap::new()),
            submissions: AtomicUsize::new(0),
            get_jobs: AtomicUsize::new(0),
            deletes: AtomicUsize::new(0),
            last_submission: Mutex::new(None),
        });
        let router = axum::Router::new()
            .route("/molly/v1/capabilities", get(molly_capabilities))
            .route("/molly/v1/jobs", post(molly_submit))
            .route(
                "/molly/v1/jobs/{id}",
                get(molly_get_job).delete(molly_delete_job),
            )
            .route("/molly/v1/jobs/{id}/result", get(molly_result))
            .with_state(state.clone());
        MockMollyServer {
            base_url: serve(router).await,
            state,
        }
    }

    pub fn base_url(&self) -> String {
        self.base_url.clone()
    }

    pub async fn submission_count(&self) -> usize {
        self.state.submissions.load(Ordering::SeqCst)
    }

    pub async fn get_job_count(&self) -> usize {
        self.state.get_jobs.load(Ordering::SeqCst)
    }

    pub async fn delete_count(&self) -> usize {
        self.state.deletes.load(Ordering::SeqCst)
    }

    pub async fn last_submission(&self) -> Option<Value> {
        self.state.last_submission.lock().await.clone()
    }
}

async fn molly_capabilities(State(state): State<Arc<MollyState>>) -> Response {
    let (inputs, outputs): (&[&str], &[&str]) = match state.mode {
        MollyMode::ImageOnly => (&["image"], &["glb"]),
        MollyMode::UnknownCapabilities => (&[], &["glb"]),
        MollyMode::ImageService => (&["text"], &["image"]),
        MollyMode::NoGlbOutput => (&["text", "image"], &["image"]),
        MollyMode::OmittedOutputs => (&["text", "image"], &[]),
        _ => (&["text", "image"], &["glb", "image"]),
    };
    let mut payload = json!({
        "protocol": "molly/v1",
        "inputs": inputs,
        "outputs": outputs,
        "supportsEdit": true,
        "supportsRegionEdit": state.mode != MollyMode::ImageService,
        "supportsMultiView": false,
        "supportsTexturing": true,
        "reportsProgress": true,
        "maxImages": 4
    });
    if state.mode == MollyMode::WithModels {
        payload["models"] = json!(["picture-model-a", "picture-model-b"]);
    }
    if state.mode == MollyMode::OmittedOutputs {
        // Actually omit the field (not merely send []): the
        // provider test must verify missing-field deserialization.
        if let Some(obj) = payload.as_object_mut() {
            obj.remove("outputs");
        }
    }
    Json(payload).into_response()
}

async fn molly_submit(State(state): State<Arc<MollyState>>, Json(body): Json<Value>) -> Response {
    let count = state.submissions.fetch_add(1, Ordering::SeqCst) + 1;
    *state.last_submission.lock().await = Some(body.clone());
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let job = MockJob {
        polls: 0,
        cancelled: false,
    };
    state.jobs.lock().await.insert(id.clone(), job);
    if state.mode == MollyMode::RedirectSubmit && count == 1 {
        return (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, "/molly/v1/jobs")],
        )
            .into_response();
    }
    if (state.mode == MollyMode::UnknownSubmission
        || state.mode == MollyMode::UnknownSubmissionUnreachableGet)
        && count == 1
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "response lost"})),
        )
            .into_response();
    }
    Json(json!({"id": id, "status": "running", "progress": 10})).into_response()
}

async fn molly_get_job(State(state): State<Arc<MollyState>>, Path(id): Path<String>) -> Response {
    state.get_jobs.fetch_add(1, Ordering::SeqCst);
    if state.mode == MollyMode::AlwaysFailGet
        || state.mode == MollyMode::UnknownSubmissionUnreachableGet
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "down"})),
        )
            .into_response();
    }
    let mut jobs = state.jobs.lock().await;
    let Some(job) = jobs.get_mut(&id) else {
        return (StatusCode::NOT_FOUND, Json(json!({"error": "no such job"}))).into_response();
    };
    if state.mode == MollyMode::GarbageStatus {
        return Json(json!({"id": id, "status": "banana"})).into_response();
    }
    if job.cancelled {
        return Json(json!({"id": id, "status": "cancelled"})).into_response();
    }
    job.polls += 1;
    let payload = match state.mode {
        MollyMode::JobFails => {
            json!({"id": id, "status": "failed", "error": "the key sekrit is not valid here"})
        }
        MollyMode::SlowRunning => {
            json!({"id": id, "status": "running", "stage": "Still working", "progress": 30})
        }
        _ => {
            if job.polls <= 1 {
                json!({"id": id, "status": "running", "stage": "Generating", "progress": 50})
            } else {
                json!({"id": id, "status": "succeeded", "progress": 100})
            }
        }
    };
    Json(payload).into_response()
}

async fn molly_delete_job(
    State(state): State<Arc<MollyState>>,
    Path(id): Path<String>,
) -> Response {
    state.deletes.fetch_add(1, Ordering::SeqCst);
    let mut jobs = state.jobs.lock().await;
    if let Some(job) = jobs.get_mut(&id) {
        job.cancelled = true;
    }
    Json(json!({"id": id, "status": "cancelled"})).into_response()
}

/// Encoder-produced 1x1 RGBA PNG fixture (a hand-typed base64 blob
/// previously shipped here did not decode).
pub fn fixture_png_1x1() -> Vec<u8> {
    let mut bytes: Vec<u8> = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("png fixture header");
    writer
        .write_image_data(&[200u8, 30, 30, 255])
        .expect("png fixture data");
    drop(writer);
    bytes
}

#[cfg(test)]
mod fixture_tests {
    use super::fixture_png_1x1;
    use std::io::Cursor;

    #[test]
    fn image_service_png_fixture_decodes() {
        let bytes = fixture_png_1x1();
        let decoder = png::Decoder::new(Cursor::new(&bytes));
        let mut reader = decoder.read_info().expect("png header parses");
        let mut out = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut out).expect("png frame decodes");
        assert_eq!((info.width, info.height), (1, 1));
        assert_eq!(&out[..4], &[200, 30, 30, 255]);
    }
}

async fn molly_result(State(state): State<Arc<MollyState>>, Path(id): Path<String>) -> Response {
    if state.mode == MollyMode::SlowResult {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
    let jobs = state.jobs.lock().await;
    let Some(job) = jobs.get(&id) else {
        return (StatusCode::NOT_FOUND, Json(json!({"error": "no such job"}))).into_response();
    };
    if job.cancelled || job.polls <= 1 {
        return (StatusCode::CONFLICT, Json(json!({"error": "not ready"}))).into_response();
    }
    if state.mode == MollyMode::ImageService {
        // A real 1x1 PNG so image-version handling sees image bytes.
        return (
            [(header::CONTENT_TYPE, "image/png")],
            Bytes::from(fixture_png_1x1()),
        )
            .into_response();
    }
    let bytes = build_cube_glb(1.0);
    (
        [(header::CONTENT_TYPE, "model/gltf-binary")],
        Bytes::from(bytes),
    )
        .into_response()
}

// -- Mock ComfyUI-shaped server ----------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComfyMode {
    /// History completes on the second poll with a GLB output.
    Normal,
    /// History answers 200 with an unreadable body on every poll
    /// after the first (recovery-marker tests).
    GarbageHistory,
    /// History answers 200 with an unreadable body on the second poll
    /// only, then completes with a GLB output (transient glitch).
    GarbageHistoryOnce,
    /// History never contains output (cancellation tests).
    NeverFinishes,
    /// POST /prompt answers 200 with an unreadable body.
    GarbagePromptReply,
    /// History succeeds terminally with only a PNG output (no GLB).
    SuccessWithoutGlb,
}

struct ComfyState {
    mode: ComfyMode,
    history_polls: AtomicUsize,
    interrupts: AtomicUsize,
    queue_deletes: AtomicUsize,
    last_delete_body: Mutex<Option<Value>>,
    last_prompt_body: Mutex<Option<Value>>,
    last_view_filename: Mutex<Option<String>>,
}

pub struct MockComfyServer {
    base_url: String,
    state: Arc<ComfyState>,
}

impl MockComfyServer {
    pub async fn start(mode: ComfyMode) -> Self {
        let state = Arc::new(ComfyState {
            mode,
            history_polls: AtomicUsize::new(0),
            interrupts: AtomicUsize::new(0),
            queue_deletes: AtomicUsize::new(0),
            last_delete_body: Mutex::new(None),
            last_prompt_body: Mutex::new(None),
            last_view_filename: Mutex::new(None),
        });
        let router = axum::Router::new()
            .route("/prompt", post(comfy_prompt))
            .route("/history/{prompt_id}", get(comfy_history))
            .route("/view", get(comfy_view))
            .route("/interrupt", post(comfy_interrupt))
            .route("/queue", get(comfy_queue).post(comfy_queue_delete))
            .with_state(state.clone());
        MockComfyServer {
            base_url: serve(router).await,
            state,
        }
    }

    pub fn base_url(&self) -> String {
        self.base_url.clone()
    }

    pub async fn last_prompt_body(&self) -> Option<Value> {
        self.state.last_prompt_body.lock().await.clone()
    }

    pub async fn view_filename(&self) -> Option<String> {
        self.state.last_view_filename.lock().await.clone()
    }

    pub async fn history_poll_count(&self) -> usize {
        self.state.history_polls.load(Ordering::SeqCst)
    }

    pub async fn interrupt_count(&self) -> usize {
        self.state.interrupts.load(Ordering::SeqCst)
    }

    pub async fn queue_delete_count(&self) -> usize {
        self.state.queue_deletes.load(Ordering::SeqCst)
    }

    pub async fn last_delete_body(&self) -> Option<Value> {
        self.state.last_delete_body.lock().await.clone()
    }
}

async fn comfy_prompt(State(state): State<Arc<ComfyState>>, Json(body): Json<Value>) -> Response {
    *state.last_prompt_body.lock().await = Some(body);
    if state.mode == ComfyMode::GarbagePromptReply {
        return (
            [(header::CONTENT_TYPE, "text/plain")],
            Bytes::from_static(b"not json at all"),
        )
            .into_response();
    }
    Json(json!({"prompt_id": "comfy-1", "number": 1, "node_errors": {}})).into_response()
}

async fn comfy_history(
    State(state): State<Arc<ComfyState>>,
    Path(prompt_id): Path<String>,
) -> Response {
    let poll = state.history_polls.fetch_add(1, Ordering::SeqCst) + 1;
    if state.mode == ComfyMode::NeverFinishes || poll <= 1 {
        return Json(json!({})).into_response();
    }
    if state.mode == ComfyMode::GarbageHistory
        || (state.mode == ComfyMode::GarbageHistoryOnce && poll == 2)
    {
        return (
            [(header::CONTENT_TYPE, "text/plain")],
            Bytes::from_static(b"not json at all"),
        )
            .into_response();
    }
    if state.mode == ComfyMode::SuccessWithoutGlb {
        return Json(json!({
            prompt_id: {
                "outputs": {
                    "3": {"files": [
                        {"filename": "preview.png", "subfolder": "", "type": "output"}
                    ]}
                },
                "status": {"status_str": "success", "completed": true}
            }
        }))
        .into_response();
    }
    Json(json!({
        prompt_id: {
            "outputs": {
                "3": {"files": [
                    {"filename": "preview.png", "subfolder": "", "type": "output"},
                    {"filename": "model.glb", "subfolder": "", "type": "output"}
                ]}
            },
            "status": {"status_str": "success", "completed": true}
        }
    }))
    .into_response()
}

async fn comfy_view(
    State(state): State<Arc<ComfyState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    *state.last_view_filename.lock().await = params.get("filename").cloned();
    let bytes = build_cube_glb(1.0);
    (
        [(header::CONTENT_TYPE, "model/gltf-binary")],
        Bytes::from(bytes),
    )
        .into_response()
}

async fn comfy_interrupt(State(state): State<Arc<ComfyState>>) -> Response {
    state.interrupts.fetch_add(1, Ordering::SeqCst);
    Json(json!({})).into_response()
}

async fn comfy_queue_delete(
    State(state): State<Arc<ComfyState>>,
    Json(body): Json<Value>,
) -> Response {
    state.queue_deletes.fetch_add(1, Ordering::SeqCst);
    *state.last_delete_body.lock().await = Some(body);
    Json(json!({})).into_response()
}

async fn comfy_queue() -> Response {
    Json(json!({"queue_running": [], "queue_pending": []})).into_response()
}
