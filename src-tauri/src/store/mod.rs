//! Local store: SQLite (WAL) plus content-hash blob files under one
//! root folder (Architecture section 10.1).
//!
//! Layout under the root:
//!
//! ```text
//! <root>/molly.db            SQLite database (WAL)
//! <root>/assets/<hash>/blob.glb   immutable blobs, named by SHA-256 hash
//! <root>/tmp/review/         temporary review images (swept at start)
//! <root>/logs/
//! ```
//!
//! All writes go through a single dedicated writer thread that owns the
//! write connection; reads open their own short-lived connections in WAL
//! mode. Asset versions are insert-only rows (enforced by triggers in
//! migration 2) — a new write always creates a new version.
//!
//! The root defaults to `%USERPROFILE%\.molly` and can be overridden by
//! the `MOLLY_HOME` environment variable or by passing a path to
//! [`Store::open`] (tests always pass an explicit temporary path).

use std::fmt;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::clock::{system_now_ms, Clock};
use crate::inspector::AssetTraits;

const MIGRATIONS: &[(i64, &str)] = &[
    (1, include_str!("migrations/0001_initial.sql")),
    (
        2,
        include_str!("migrations/0002_indexes_and_immutability.sql"),
    ),
    (3, include_str!("migrations/0003_profiles.sql")),
    (4, include_str!("migrations/0004_conversation.sql")),
    (5, include_str!("migrations/0005_job_revision.sql")),
    (6, include_str!("migrations/0006_workspace_delete.sql")),
];

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    Database(String),
    Io(String),
    NotFound(String),
    WriterGone,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Database(detail) => write!(f, "store database error: {detail}"),
            StoreError::Io(detail) => write!(f, "store file error: {detail}"),
            StoreError::NotFound(what) => write!(f, "{what} not found"),
            StoreError::WriterGone => write!(f, "store writer stopped"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        StoreError::Database(error.to_string())
    }
}

impl From<std::io::Error> for StoreError {
    fn from(error: std::io::Error) -> Self {
        StoreError::Io(error.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub id: String,
    pub title: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    /// Messages persisted in this workspace. The sidebar hides chats
    /// that never started: a chat counts as started once it holds a
    /// message or an imported reference picture (see
    /// `image_card_count`).
    pub message_count: i64,
    /// Reference-image cards in this workspace (an imported picture
    /// starts a chat without any message yet).
    pub image_card_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asset {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetVersion {
    pub id: String,
    pub asset_id: String,
    pub workspace_id: String,
    pub version_number: i64,
    pub parent_version_id: Option<String>,
    pub blob_hash: String,
    pub kind: String,
    pub mime: String,
    pub tool_id: String,
    pub job_id: Option<String>,
    pub params_json: String,
    pub traits: AssetTraits,
    pub byte_len: i64,
    pub created_at_ms: i64,
    /// Absolute blob path on disk, filled in when read from the store.
    pub path: String,
    /// Whether this version is a delivered (default) one, computed
    /// on read: a completed job persisted it as its result version
    /// (`jobs.result_version_id`, written when the delivery event
    /// completes), or it was stored directly with no job (import /
    /// seed). Candidate versions of a still-running, failed or
    /// cancelled run are not delivered, so the viewer never falls
    /// back to a later rejected attempt over the delivered one.
    pub delivered: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetWithVersions {
    pub asset: Asset,
    pub versions: Vec<AssetVersion>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportRecord {
    pub id: String,
    pub version_id: String,
    pub path: String,
    pub byte_len: i64,
    pub created_at_ms: i64,
}

/// A connection profile (Settings → Models). Holds no secret: the
/// API key, if any, lives in the system credential store under
/// `profile:<id>:api-key` and is never serialized with the profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionProfile {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub base_url: String,
    pub model_id: Option<String>,
    pub adapter: String,
    pub options_json: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// One durable conversation message (Milestone 3). `role` is
/// `"user"` or `"assistant"`; specialist roles never speak to the user.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub id: String,
    pub workspace_id: String,
    pub role: String,
    pub content: String,
    pub created_at_ms: i64,
}

/// One reference-image card. The card is one identity for its whole
/// life: delivery moves it, edits add versions to its asset, and the
/// card row is updated in place — never copied into a second card.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageCard {
    pub id: String,
    pub workspace_id: String,
    pub asset_id: Option<String>,
    pub version_id: Option<String>,
    /// `"creating"`, `"ready"`, `"failed"`, or `"cancelled"` (the
    /// user stopped a first picture, so there is no version to show).
    pub state: String,
    pub stage: String,
    /// Real progress only, when a service reports it; never invented.
    pub progress_percent: Option<i64>,
    pub prompt: String,
    pub error: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// One model in a profile's catalog. `source` is `"provider"`,
/// `"builtin"` or `"manual"`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModel {
    pub profile_id: String,
    pub model_id: String,
    pub vision_capable: bool,
    pub source: String,
}

/// The persisted shape of a job. The job engine owns the semantics
/// (statuses, leases); the store just holds rows.
#[derive(Debug, Clone)]
pub struct JobRow {
    pub id: String,
    pub workspace_id: String,
    pub tool_id: String,
    pub status: String,
    pub lease_token: Option<String>,
    pub lease_expires_at: Option<i64>,
    pub input_version_id: Option<String>,
    pub result_version_id: Option<String>,
    pub submission_unknown: bool,
    pub external_job_id: Option<String>,
    pub attempt: i64,
    pub max_attempts: i64,
    pub next_retry_at: Option<i64>,
    pub last_error: Option<String>,
    pub params_json: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    /// Optimistic-concurrency revision: incremented by every
    /// mutation; conditional transitions must match the revision
    /// that was read (unlike `updated_at`, it cannot collide when
    /// two writes land in the same millisecond).
    pub revision: i64,
}

/// Default store root: `MOLLY_HOME` if set, else `%USERPROFILE%\.molly`.
pub fn default_root() -> PathBuf {
    if let Ok(override_path) = std::env::var("MOLLY_HOME") {
        if !override_path.trim().is_empty() {
            return PathBuf::from(override_path);
        }
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".molly")
}

/// SHA-256 of `bytes` as lowercase hex — the blob identity.
pub fn hash_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

enum Request {
    CreateWorkspace {
        id: String,
        title: String,
        now_ms: i64,
        reply: SyncSender<Result<Workspace>>,
    },
    RenameWorkspace {
        id: String,
        title: String,
        now_ms: i64,
        reply: SyncSender<Result<Workspace>>,
    },
    DeleteWorkspace {
        id: String,
        now_ms: i64,
        reply: SyncSender<Result<bool>>,
    },
    CreateAsset {
        id: String,
        workspace_id: String,
        name: String,
        now_ms: i64,
        reply: SyncSender<Result<Asset>>,
    },
    InsertBlobRow {
        hash: String,
        byte_len: i64,
        now_ms: i64,
        reply: SyncSender<Result<()>>,
    },
    DeleteAssetIfEmpty {
        id: String,
        now_ms: i64,
        reply: SyncSender<Result<bool>>,
    },
    CreateVersion {
        new_version: NewVersion,
        reply: SyncSender<Result<AssetVersion>>,
    },
    InsertJob {
        row: JobRow,
        reply: SyncSender<Result<()>>,
    },
    UpdateJob {
        row: JobRow,
        reply: SyncSender<Result<()>>,
    },
    /// Conditional job transition: applies only when status, lease
    /// token and revision still match the snapshot the caller
    /// validated — lease validation (against the writer's clock,
    /// read inside the transaction) and mutation are one atomic
    /// compare-and-swap in the writer.
    UpdateJobTransition {
        row: JobRow,
        expected_status: String,
        expected_token: Option<String>,
        expected_revision: i64,
        require_unexpired: bool,
        clock: Arc<dyn Clock>,
        reply: SyncSender<Result<bool>>,
    },
    /// Atomically (one transaction): verify the job's lease, insert
    /// the new version, and mark the job succeeded with that result,
    /// returning both the version and the completed job row.
    PublishVersion {
        new_version: NewVersion,
        job_id: String,
        lease_token: String,
        clock: Arc<dyn Clock>,
        reply: SyncSender<Result<Option<(AssetVersion, JobRow)>>>,
    },
    InsertExport {
        id: String,
        version_id: String,
        path: String,
        byte_len: i64,
        now_ms: i64,
        reply: SyncSender<Result<ExportRecord>>,
    },
    InsertUsage {
        workspace_id: Option<String>,
        job_id: Option<String>,
        tool_id: Option<String>,
        kind: String,
        amount: i64,
        unit: String,
        now_ms: i64,
        reply: SyncSender<Result<()>>,
    },
    UpsertProfile {
        profile: ConnectionProfile,
        now_ms: i64,
        reply: SyncSender<Result<ConnectionProfile>>,
    },
    /// Model-only profile update: verifies catalog membership and
    /// updates just the chosen model + timestamp, in one
    /// transaction. `Ok(None)` when the profile no longer exists
    /// or the model is not (or no longer) listed for it.
    UpdateProfileModel {
        profile_id: String,
        model_id: String,
        now_ms: i64,
        reply: SyncSender<Result<Option<ConnectionProfile>>>,
    },
    DeleteProfile {
        id: String,
        now_ms: i64,
        reply: SyncSender<Result<()>>,
    },
    ReplaceCatalog {
        profile_id: String,
        models: Vec<CatalogModel>,
        now_ms: i64,
        reply: SyncSender<Result<()>>,
    },
    UpsertCatalogModel {
        model: CatalogModel,
        now_ms: i64,
        reply: SyncSender<Result<()>>,
    },
    UpsertBrief {
        workspace_id: String,
        brief_json: String,
        now_ms: i64,
        reply: SyncSender<Result<()>>,
    },
    InsertMessage {
        message: Message,
        reply: SyncSender<Result<()>>,
    },
    /// With `unless_newer`, the update is skipped (in the same
    /// statement) when the stored card was written later than `card`;
    /// the reply says whether the row was written.
    UpsertImageCard {
        card: ImageCard,
        unless_newer: bool,
        reply: SyncSender<Result<bool>>,
    },
    /// Atomically persists one image version and its card update in
    /// a single writer transaction: the version row and the card row
    /// commit together, so a failed card save can never leave an
    /// orphan version visible in history. `CardMoved` is emitted by
    /// the caller only after this commits. Blobs stay outside (they
    /// are content-addressed and reusable); assets are created
    /// beforehand and cleaned up as empty on failure by the caller.
    PersistImageVersion {
        new_version: NewVersion,
        card: ImageCard,
        reply: SyncSender<Result<AssetVersion>>,
    },
    ApproveImage {
        version_id: String,
        workspace_id: String,
        now_ms: i64,
        reply: SyncSender<Result<()>>,
    },
    SetSetting {
        key: String,
        value: String,
        now_ms: i64,
        reply: SyncSender<Result<()>>,
    },
}

/// Everything needed to append a new version row except the id and the
/// per-asset version number, which the writer assigns in its transaction.
#[derive(Debug, Clone)]
pub struct NewVersion {
    pub id: String,
    pub asset_id: String,
    pub workspace_id: String,
    pub parent_version_id: Option<String>,
    pub blob_hash: String,
    pub kind: String,
    pub mime: String,
    pub tool_id: String,
    pub job_id: Option<String>,
    pub params_json: String,
    pub traits: AssetTraits,
    pub byte_len: i64,
    pub created_at_ms: i64,
}

/// The note on a picture card that was still being made when the
/// app closed.
pub const INTERRUPTED_PICTURE: &str =
    "This picture was interrupted when the app closed. Ask again, or make a new version.";

/// Handle to the store. Cloning is cheap; all clones talk to the same
/// single writer thread.
#[derive(Clone)]
pub struct Store {
    root: PathBuf,
    writer: SyncSender<Request>,
    blob_lock: Arc<Mutex<()>>,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Opens (creating if needed) the store at `root`, runs pending
    /// migrations, and starts the single writer thread.
    pub fn open(root: PathBuf) -> Result<Store> {
        fs::create_dir_all(root.join("assets"))?;
        fs::create_dir_all(root.join("tmp").join("review"))?;
        fs::create_dir_all(root.join("logs"))?;

        let db_path = root.join("molly.db");
        let (ready_tx, ready_rx) = sync_channel::<Result<()>>(1);
        let (tx, rx) = sync_channel::<Request>(128);
        std::thread::Builder::new()
            .name("molly-store-writer".to_string())
            .spawn(move || writer_loop(db_path, rx, ready_tx))
            .map_err(StoreError::from)?;
        ready_rx.recv().map_err(|_| StoreError::WriterGone)??;

        Ok(Store {
            root,
            writer: tx,
            blob_lock: Arc::new(Mutex::new(())),
        })
    }

    /// Opens the store at [`default_root`].
    pub fn open_default() -> Result<Store> {
        Store::open(default_root())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn db_path(&self) -> PathBuf {
        self.root.join("molly.db")
    }

    /// Absolute path of the blob file for `hash`.
    pub fn blob_path(&self, hash: &str) -> PathBuf {
        self.root.join("assets").join(hash).join("blob.glb")
    }

    /// Opens a short-lived read connection (WAL allows concurrent
    /// readers while the writer thread works).
    pub fn open_read_connection(&self) -> Result<Connection> {
        let conn = Connection::open(self.db_path())?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(conn)
    }

    fn send<T>(&self, request: impl FnOnce(SyncSender<Result<T>>) -> Request) -> Result<T> {
        let (reply_tx, reply_rx) = sync_channel::<Result<T>>(1);
        self.writer
            .send(request(reply_tx))
            .map_err(|_| StoreError::WriterGone)?;
        reply_rx.recv().map_err(|_| StoreError::WriterGone)?
    }

    // -- Workspaces ----------------------------------------------------

    pub fn create_workspace(&self, title: &str) -> Result<Workspace> {
        let now_ms = system_now_ms();
        let id = uuid::Uuid::new_v4().to_string();
        let title = title.to_string();
        self.send(move |reply| Request::CreateWorkspace {
            id,
            title,
            now_ms,
            reply,
        })
    }

    pub fn list_workspaces(&self) -> Result<Vec<Workspace>> {
        let conn = self.open_read_connection()?;
        let mut stmt = conn.prepare(
            "SELECT id, title, created_at, updated_at, \
             (SELECT COUNT(*) FROM messages WHERE workspace_id = workspaces.id), \
             (SELECT COUNT(*) FROM image_cards WHERE workspace_id = workspaces.id) \
             FROM workspaces ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(Workspace {
                id: row.get(0)?,
                title: row.get(1)?,
                created_at_ms: row.get(2)?,
                updated_at_ms: row.get(3)?,
                message_count: row.get(4)?,
                image_card_count: row.get(5)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    /// Renames one workspace (sidebar rename). The id and history
    /// never change; only the title the user sees does.
    pub fn rename_workspace(&self, id: &str, title: &str) -> Result<Workspace> {
        let now_ms = system_now_ms();
        let title = title.trim().to_string();
        if title.is_empty() {
            return Err(StoreError::Database(
                "Give this chat a name first.".to_string(),
            ));
        }
        let id = id.to_string();
        self.send(move |reply| Request::RenameWorkspace {
            id,
            title,
            now_ms,
            reply,
        })
    }

    /// Deletes one chat and everything in it: messages, brief, picture
    /// cards and approvals, jobs, exports, usage rows, assets and their
    /// versions, and the blobs no other chat's version still references
    /// (rows and files). Returns false when the chat does not exist.
    /// The caller cancels running jobs for the chat first.
    pub fn delete_workspace(&self, id: &str) -> Result<bool> {
        let now_ms = system_now_ms();
        let id = id.to_string();
        self.send(move |reply| Request::DeleteWorkspace { id, now_ms, reply })
    }

    pub fn get_workspace(&self, id: &str) -> Result<Option<Workspace>> {
        let conn = self.open_read_connection()?;
        conn.query_row(
            "SELECT id, title, created_at, updated_at, \
             (SELECT COUNT(*) FROM messages WHERE workspace_id = workspaces.id), \
             (SELECT COUNT(*) FROM image_cards WHERE workspace_id = workspaces.id) \
             FROM workspaces WHERE id = ?1",
            params![id],
            |row| {
                Ok(Workspace {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    created_at_ms: row.get(2)?,
                    updated_at_ms: row.get(3)?,
                    message_count: row.get(4)?,
                    image_card_count: row.get(5)?,
                })
            },
        )
        .optional()
        .map_err(StoreError::from)
    }

    // -- Assets and versions -------------------------------------------

    pub fn create_asset(&self, workspace_id: &str, name: &str) -> Result<Asset> {
        let now_ms = system_now_ms();
        let id = uuid::Uuid::new_v4().to_string();
        let workspace_id = workspace_id.to_string();
        let name = name.to_string();
        self.send(move |reply| Request::CreateAsset {
            id,
            workspace_id,
            name,
            now_ms,
            reply,
        })
    }

    pub fn get_asset(&self, id: &str) -> Result<Option<Asset>> {
        let conn = self.open_read_connection()?;
        conn.query_row(
            "SELECT id, workspace_id, name, created_at FROM assets WHERE id = ?1",
            params![id],
            row_to_asset,
        )
        .optional()
        .map_err(StoreError::from)
    }

    pub fn list_assets(&self, workspace_id: &str) -> Result<Vec<Asset>> {
        let conn = self.open_read_connection()?;
        let mut stmt = conn.prepare(
            "SELECT id, workspace_id, name, created_at FROM assets \
             WHERE workspace_id = ?1 ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map(params![workspace_id], row_to_asset)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    pub fn list_versions(&self, asset_id: &str) -> Result<Vec<AssetVersion>> {
        let conn = self.open_read_connection()?;
        let mut stmt = conn.prepare(
            "SELECT id, asset_id, workspace_id, version_number, parent_version_id, \
             blob_hash, kind, mime, tool_id, job_id, params_json, traits_json, \
             byte_len, created_at, \
             CASE WHEN job_id IS NULL \
                  OR EXISTS (SELECT 1 FROM jobs WHERE jobs.result_version_id = asset_versions.id \
                             AND jobs.status = 'succeeded' AND jobs.tool_id = 'generate') \
                  THEN 1 ELSE 0 END \
             FROM asset_versions \
             WHERE asset_id = ?1 ORDER BY version_number",
        )?;
        let rows = stmt.query_map(params![asset_id], |row| self.row_to_version(row))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    pub fn list_assets_with_versions(&self, workspace_id: &str) -> Result<Vec<AssetWithVersions>> {
        let mut out = Vec::new();
        for asset in self.list_assets(workspace_id)? {
            let versions = self.list_versions(&asset.id)?;
            out.push(AssetWithVersions { asset, versions });
        }
        Ok(out)
    }

    /// Every asset with its versions, across all workspaces (the
    /// Gallery reads everything from here, newest workspace order
    /// matching `list_workspaces`).
    pub fn list_all_assets_with_versions(&self) -> Result<Vec<AssetWithVersions>> {
        let mut out = Vec::new();
        for workspace in self.list_workspaces()? {
            out.extend(self.list_assets_with_versions(&workspace.id)?);
        }
        Ok(out)
    }

    pub fn get_version(&self, id: &str) -> Result<Option<AssetVersion>> {
        let conn = self.open_read_connection()?;
        match conn.query_row(
            "SELECT id, asset_id, workspace_id, version_number, parent_version_id, \
             blob_hash, kind, mime, tool_id, job_id, params_json, traits_json, \
             byte_len, created_at, \
             CASE WHEN job_id IS NULL \
                  OR EXISTS (SELECT 1 FROM jobs WHERE jobs.result_version_id = asset_versions.id \
                             AND jobs.status = 'succeeded' AND jobs.tool_id = 'generate') \
                  THEN 1 ELSE 0 END \
             FROM asset_versions WHERE id = ?1",
            params![id],
            |row| self.row_to_version(row),
        ) {
            Ok(version) => Ok(Some(version)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(StoreError::from(e)),
        }
    }

    fn row_to_version(&self, row: &rusqlite::Row<'_>) -> rusqlite::Result<AssetVersion> {
        let blob_hash: String = row.get(5)?;
        let traits_json: String = row.get(11)?;
        let traits: AssetTraits = serde_json::from_str(&traits_json).unwrap_or_default();
        Ok(AssetVersion {
            id: row.get(0)?,
            asset_id: row.get(1)?,
            workspace_id: row.get(2)?,
            version_number: row.get(3)?,
            parent_version_id: row.get(4)?,
            kind: row.get(6)?,
            mime: row.get(7)?,
            tool_id: row.get(8)?,
            job_id: row.get(9)?,
            params_json: row.get(10)?,
            traits,
            byte_len: row.get(12)?,
            created_at_ms: row.get(13)?,
            path: self.blob_path(&blob_hash).to_string_lossy().into_owned(),
            blob_hash,
            delivered: row.get::<_, i64>(14)? != 0,
        })
    }

    /// Appends a new immutable version row. The per-asset version number
    /// is assigned inside the writer transaction, so concurrent writers
    /// can never collide or overwrite.
    pub fn create_version(&self, new_version: NewVersion) -> Result<AssetVersion> {
        // The writer returns the row with the assigned version number;
        // the path is filled in below the same way reads fill it.
        self.send(move |reply| Request::CreateVersion { new_version, reply })
            .map(|mut version| {
                version.path = self
                    .blob_path(&version.blob_hash)
                    .to_string_lossy()
                    .into_owned();
                version
            })
    }

    // -- Blobs ----------------------------------------------------------

    /// Stores `bytes` as a content-hash blob (deduplicated) and returns
    /// the hash. Existing blob files are never rewritten.
    pub fn store_blob(&self, bytes: &[u8]) -> Result<String> {
        let hash = hash_bytes(bytes);
        let _guard = self.blob_lock.lock().expect("blob lock poisoned");
        let dir = self.root.join("assets").join(&hash);
        let final_path = dir.join("blob.glb");
        if !final_path.exists() {
            fs::create_dir_all(&dir)?;
            let tmp_path = dir.join(format!(".blob-{}.tmp", uuid::Uuid::new_v4()));
            {
                let mut file = fs::File::create(&tmp_path)?;
                file.write_all(bytes)?;
            }
            match fs::rename(&tmp_path, &final_path) {
                Ok(()) => {}
                Err(e) => {
                    let _ = fs::remove_file(&tmp_path);
                    // Another writer may have landed the same blob; the
                    // lock makes that unlikely, but never overwrite.
                    if !final_path.exists() {
                        return Err(StoreError::Io(e.to_string()));
                    }
                }
            }
        }
        let now_ms = system_now_ms();
        let byte_len = bytes.len() as i64;
        let hash_for_request = hash.clone();
        self.send(move |reply| Request::InsertBlobRow {
            hash: hash_for_request,
            byte_len,
            now_ms,
            reply,
        })?;
        Ok(hash)
    }

    /// Deletes an asset row that has no versions yet (reconciling a
    /// failed first persistence, so no empty asset is left behind).
    /// Assets with versions are kept. Returns whether a row went.
    pub fn delete_asset_if_empty(&self, id: &str) -> Result<bool> {
        let now_ms = system_now_ms();
        let id = id.to_string();
        self.send(move |reply| Request::DeleteAssetIfEmpty { id, now_ms, reply })
    }

    pub fn read_blob(&self, hash: &str) -> Result<Vec<u8>> {
        fs::read(self.blob_path(hash)).map_err(StoreError::from)
    }

    pub fn blob_exists(&self, hash: &str) -> bool {
        self.blob_path(hash).exists()
    }

    pub fn blob_count(&self) -> Result<i64> {
        let conn = self.open_read_connection()?;
        conn.query_row("SELECT COUNT(*) FROM blobs", [], |row| row.get(0))
            .map_err(StoreError::from)
    }

    // -- Jobs ------------------------------------------------------------

    pub fn insert_job(&self, row: JobRow) -> Result<()> {
        self.send(move |reply| Request::InsertJob { row, reply })
    }

    pub fn update_job(&self, row: &JobRow) -> Result<()> {
        let row = row.clone();
        self.send(move |reply| Request::UpdateJob { row, reply })
    }

    /// Atomic compare-and-swap job transition: the row is rewritten
    /// only if its status, lease token and revision still equal
    /// the expected snapshot and (when `require_unexpired`) its
    /// lease has not expired at the time the writer applies the
    /// transition — the expiry time is read from `clock` inside
    /// the writer transaction, not captured by the caller.
    /// Returns whether it applied — a stale snapshot can never
    /// overwrite a concurrent transition.
    pub fn update_job_transition(
        &self,
        row: &JobRow,
        expected_status: &str,
        expected_token: Option<&str>,
        expected_revision: i64,
        require_unexpired: bool,
        clock: Arc<dyn Clock>,
    ) -> Result<bool> {
        let row = row.clone();
        let expected_status = expected_status.to_string();
        let expected_token = expected_token.map(str::to_string);
        self.send(move |reply| Request::UpdateJobTransition {
            row,
            expected_status,
            expected_token,
            expected_revision,
            require_unexpired,
            clock,
            reply,
        })
    }

    /// Atomically inserts `new_version` and marks the job succeeded
    /// with it, provided the lease token still matches the running
    /// job and has not expired at the time the writer applies the
    /// transaction (read from `clock` inside it). Returns the new
    /// version and the completed job row from that same
    /// transaction. `Ok(None)` means the lease check failed and
    /// nothing was written.
    pub fn publish_version_and_complete(
        &self,
        new_version: NewVersion,
        job_id: &str,
        lease_token: &str,
        clock: Arc<dyn Clock>,
    ) -> Result<Option<(AssetVersion, JobRow)>> {
        let job_id = job_id.to_string();
        let lease_token = lease_token.to_string();
        self.send(move |reply| Request::PublishVersion {
            new_version,
            job_id,
            lease_token,
            clock,
            reply,
        })
        .map(|maybe| {
            maybe.map(|(mut version, job)| {
                version.path = self
                    .blob_path(&version.blob_hash)
                    .to_string_lossy()
                    .into_owned();
                (version, job)
            })
        })
    }

    pub fn get_job(&self, id: &str) -> Result<Option<JobRow>> {
        let conn = self.open_read_connection()?;
        conn.query_row(
            "SELECT id, workspace_id, tool_id, status, lease_token, \
             lease_expires_at, input_version_id, result_version_id, \
             submission_unknown, external_job_id, attempt, max_attempts, \
             next_retry_at, last_error, params_json, created_at, updated_at, revision \
             FROM jobs WHERE id = ?1",
            params![id],
            row_to_job,
        )
        .optional()
        .map_err(StoreError::from)
    }

    pub fn list_jobs_by_status(&self, status: &str) -> Result<Vec<JobRow>> {
        let conn = self.open_read_connection()?;
        let mut stmt = conn.prepare(
            "SELECT id, workspace_id, tool_id, status, lease_token, \
             lease_expires_at, input_version_id, result_version_id, \
             submission_unknown, external_job_id, attempt, max_attempts, \
             next_retry_at, last_error, params_json, created_at, updated_at, revision \
             FROM jobs WHERE status = ?1 ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map(params![status], row_to_job)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    /// Every job recorded for one workspace, oldest first. The UI
    /// uses this to show still-running jobs again when a workspace
    /// is reopened.
    pub fn list_jobs_by_workspace(&self, workspace_id: &str) -> Result<Vec<JobRow>> {
        let conn = self.open_read_connection()?;
        let mut stmt = conn.prepare(
            "SELECT id, workspace_id, tool_id, status, lease_token, \
             lease_expires_at, input_version_id, result_version_id, \
             submission_unknown, external_job_id, attempt, max_attempts, \
             next_retry_at, last_error, params_json, created_at, updated_at, revision \
             FROM jobs WHERE workspace_id = ?1 ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map(params![workspace_id], row_to_job)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    // -- Exports and usage ------------------------------------------------

    pub fn record_export(
        &self,
        version_id: &str,
        path: &Path,
        byte_len: i64,
    ) -> Result<ExportRecord> {
        let now_ms = system_now_ms();
        let id = uuid::Uuid::new_v4().to_string();
        let version_id = version_id.to_string();
        let path = path.to_string_lossy().into_owned();
        self.send(move |reply| Request::InsertExport {
            id,
            version_id,
            path,
            byte_len,
            now_ms,
            reply,
        })
    }

    pub fn list_exports(&self, version_id: &str) -> Result<Vec<ExportRecord>> {
        let conn = self.open_read_connection()?;
        let mut stmt = conn.prepare(
            "SELECT id, version_id, path, byte_len, created_at FROM exports \
             WHERE version_id = ?1 ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map(params![version_id], |row| {
            Ok(ExportRecord {
                id: row.get(0)?,
                version_id: row.get(1)?,
                path: row.get(2)?,
                byte_len: row.get(3)?,
                created_at_ms: row.get(4)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_usage(
        &self,
        workspace_id: Option<&str>,
        job_id: Option<&str>,
        tool_id: Option<&str>,
        kind: &str,
        amount: i64,
        unit: &str,
    ) -> Result<()> {
        let now_ms = system_now_ms();
        self.send(move |reply| Request::InsertUsage {
            workspace_id: workspace_id.map(str::to_string),
            job_id: job_id.map(str::to_string),
            tool_id: tool_id.map(str::to_string),
            kind: kind.to_string(),
            amount,
            unit: unit.to_string(),
            now_ms,
            reply,
        })
    }

    // -- Connection profiles and catalog ---------------------------------

    /// Inserts or fully replaces one profile row (the caller keeps
    /// `created_at_ms` for updates). Never touches secrets.
    pub fn upsert_profile(&self, profile: ConnectionProfile) -> Result<ConnectionProfile> {
        let now_ms = profile.updated_at_ms;
        self.send(move |reply| Request::UpsertProfile {
            profile,
            now_ms,
            reply,
        })
    }

    /// Updates only a profile's chosen model (and timestamp), and
    /// only when the model is listed in that profile's catalog —
    /// catalog membership and the update commit in one writer
    /// transaction against the current row, so no stale snapshot
    /// can resurrect a deleted profile or overwrite fields saved
    /// since the caller read it. `Ok(None)` when nothing updated.
    pub fn update_profile_model(
        &self,
        profile_id: &str,
        model_id: &str,
        now_ms: i64,
    ) -> Result<Option<ConnectionProfile>> {
        let profile_id = profile_id.to_string();
        let model_id = model_id.to_string();
        self.send(move |reply| Request::UpdateProfileModel {
            profile_id,
            model_id,
            now_ms,
            reply,
        })
    }

    /// Deletes a profile and its catalog rows. Deleting the saved
    /// key is the caller's job (the credential store is separate).
    pub fn delete_profile(&self, id: &str) -> Result<()> {
        let now_ms = system_now_ms();
        let id = id.to_string();
        self.send(move |reply| Request::DeleteProfile { id, now_ms, reply })
    }

    pub fn get_profile(&self, id: &str) -> Result<Option<ConnectionProfile>> {
        let conn = self.open_read_connection()?;
        conn.query_row(
            "SELECT id, label, kind, base_url, model_id, adapter, options_json, \
             created_at, updated_at FROM connection_profiles WHERE id = ?1",
            params![id],
            row_to_profile,
        )
        .optional()
        .map_err(StoreError::from)
    }

    pub fn list_profiles(&self) -> Result<Vec<ConnectionProfile>> {
        let conn = self.open_read_connection()?;
        let mut stmt = conn.prepare(
            "SELECT id, label, kind, base_url, model_id, adapter, options_json, \
             created_at, updated_at FROM connection_profiles \
             ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map([], row_to_profile)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    /// Replaces a profile's provider/builtin catalog entries with a
    /// fresh fetch. Manually added models are always preserved.
    pub fn replace_catalog(&self, profile_id: &str, models: Vec<CatalogModel>) -> Result<()> {
        let now_ms = system_now_ms();
        let profile_id = profile_id.to_string();
        self.send(move |reply| Request::ReplaceCatalog {
            profile_id,
            models,
            now_ms,
            reply,
        })
    }

    /// Inserts or replaces one catalog entry (manual adds).
    pub fn upsert_catalog_model(&self, model: CatalogModel) -> Result<()> {
        let now_ms = system_now_ms();
        self.send(move |reply| Request::UpsertCatalogModel {
            model,
            now_ms,
            reply,
        })
    }

    pub fn list_catalog(&self, profile_id: &str) -> Result<Vec<CatalogModel>> {
        let conn = self.open_read_connection()?;
        let mut stmt = conn.prepare(
            "SELECT profile_id, model_id, vision_capable, source \
             FROM catalog_models WHERE profile_id = ?1 ORDER BY model_id",
        )?;
        let rows = stmt.query_map(params![profile_id], row_to_catalog_model)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    // -- Conversation (Milestone 3) --------------------------------------

    /// Persists the current brief JSON for one workspace (validated by
    /// the caller in `agents::brief` before it reaches here).
    pub fn upsert_brief_json(&self, workspace_id: &str, brief_json: &str) -> Result<()> {
        let now_ms = system_now_ms();
        self.send(move |reply| Request::UpsertBrief {
            workspace_id: workspace_id.to_string(),
            brief_json: brief_json.to_string(),
            now_ms,
            reply,
        })
    }

    pub fn get_brief_json(&self, workspace_id: &str) -> Result<Option<String>> {
        let conn = self.open_read_connection()?;
        conn.query_row(
            "SELECT brief_json FROM briefs WHERE workspace_id = ?1",
            params![workspace_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(StoreError::from)
    }

    pub fn insert_message(&self, workspace_id: &str, role: &str, content: &str) -> Result<Message> {
        let message = Message {
            id: uuid::Uuid::new_v4().to_string(),
            workspace_id: workspace_id.to_string(),
            role: role.to_string(),
            content: content.to_string(),
            created_at_ms: system_now_ms(),
        };
        let stored = message.clone();
        self.send(move |reply| Request::InsertMessage {
            message: stored,
            reply,
        })?;
        Ok(message)
    }

    pub fn list_messages(&self, workspace_id: &str) -> Result<Vec<Message>> {
        let conn = self.open_read_connection()?;
        let mut stmt = conn.prepare(
            // Equal timestamps tie-break on rowid — the persisted
            // insertion sequence — not on the random UUID id, so
            // transcript order survives a database reopen.
            "SELECT id, workspace_id, role, content, created_at FROM messages \
             WHERE workspace_id = ?1 ORDER BY created_at, rowid",
        )?;
        let rows = stmt.query_map(params![workspace_id], |row| {
            Ok(Message {
                id: row.get(0)?,
                workspace_id: row.get(1)?,
                role: row.get(2)?,
                content: row.get(3)?,
                created_at_ms: row.get(4)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    /// Creates or updates one image card row in place (same id for the
    /// card's whole life).
    pub fn upsert_image_card(&self, card: &ImageCard) -> Result<()> {
        let card = card.clone();
        self.send(move |reply| Request::UpsertImageCard {
            card,
            unless_newer: false,
            reply,
        })
        .map(|_| ())
    }

    /// Writes `card` only if the stored card was not written after it
    /// (`updated_at` compared inside the same writer statement, so a
    /// newer write landing in between can never be overwritten).
    /// Returns whether the card was written.
    pub fn upsert_image_card_unless_newer(&self, card: &ImageCard) -> Result<bool> {
        let card = card.clone();
        self.send(move |reply| Request::UpsertImageCard {
            card,
            unless_newer: true,
            reply,
        })
    }

    /// Atomically inserts one image version and updates its card in
    /// a single writer transaction (see `Request::PersistImageVersion`).
    pub fn persist_image_version_and_card(
        &self,
        new_version: NewVersion,
        card: &ImageCard,
    ) -> Result<AssetVersion> {
        let card = card.clone();
        self.send(move |reply| Request::PersistImageVersion {
            new_version,
            card,
            reply,
        })
        .map(|mut version| {
            version.path = self
                .blob_path(&version.blob_hash)
                .to_string_lossy()
                .into_owned();
            version
        })
    }

    fn row_to_image_card(row: &rusqlite::Row<'_>) -> rusqlite::Result<ImageCard> {
        Ok(ImageCard {
            id: row.get(0)?,
            workspace_id: row.get(1)?,
            asset_id: row.get(2)?,
            version_id: row.get(3)?,
            state: row.get(4)?,
            stage: row.get(5)?,
            progress_percent: row.get(6)?,
            prompt: row.get(7)?,
            error: row.get(8)?,
            created_at_ms: row.get(9)?,
            updated_at_ms: row.get(10)?,
        })
    }

    pub fn get_image_card(&self, id: &str) -> Result<Option<ImageCard>> {
        let conn = self.open_read_connection()?;
        conn.query_row(
            "SELECT id, workspace_id, asset_id, version_id, state, stage, \
             progress_percent, prompt, error, created_at, updated_at \
             FROM image_cards WHERE id = ?1",
            params![id],
            Self::row_to_image_card,
        )
        .optional()
        .map_err(StoreError::from)
    }

    pub fn list_image_cards(&self, workspace_id: &str) -> Result<Vec<ImageCard>> {
        let conn = self.open_read_connection()?;
        let mut stmt = conn.prepare(
            "SELECT id, workspace_id, asset_id, version_id, state, stage, \
             progress_percent, prompt, error, created_at, updated_at \
             FROM image_cards WHERE workspace_id = ?1 ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map(params![workspace_id], Self::row_to_image_card)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    /// Every reference-image card across all workspaces (Gallery).
    pub fn list_all_image_cards(&self) -> Result<Vec<ImageCard>> {
        let mut out = Vec::new();
        for workspace in self.list_workspaces()? {
            out.extend(self.list_image_cards(&workspace.id)?);
        }
        Ok(out)
    }

    /// Claims this data folder for the running app: an exclusive
    /// lock on `<root>/molly.lock`, held until the returned file is
    /// dropped (the app keeps it for its whole run). `None` means
    /// another running copy of Molly already holds it, so its work
    /// is live and startup recovery must leave it alone. An error
    /// means the lock file itself could not be opened or locked (for
    /// example it is read-only), which is not the same as another
    /// copy running and is reported as such.
    pub fn claim_instance_lock(&self) -> std::result::Result<Option<std::fs::File>, String> {
        let path = self.root().join("molly.lock");
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| format!("could not open {}: {e}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => {
                Err(format!("could not lock {}: {e}", path.display()))
            }
        }
    }

    /// Startup recovery for picture cards: nothing is working on a
    /// card at launch, so one still marked `"creating"` was cut off
    /// when the app closed. It is marked failed with a plain note
    /// (an earlier picture, if any, stays), instead of showing a
    /// placeholder that never finishes. Returns how many changed.
    ///
    /// Only cards last written before `before_ms` are touched: work
    /// this process started (or any card written after that moment)
    /// is never marked interrupted.
    pub fn fail_interrupted_image_cards(&self, before_ms: i64, now_ms: i64) -> Result<usize> {
        let mut changed = 0;
        for mut card in self.list_all_image_cards()? {
            if card.state != "creating" || card.updated_at_ms >= before_ms {
                continue;
            }
            card.state = "failed".to_string();
            card.progress_percent = None;
            card.error = Some(INTERRUPTED_PICTURE.to_string());
            card.updated_at_ms = now_ms;
            self.upsert_image_card(&card)?;
            changed += 1;
        }
        Ok(changed)
    }

    /// Records that the user approved this exact image version.
    /// Approval is separate from the version itself, so an edit
    /// request can never silently approve the new version.
    pub fn approve_image_version(&self, workspace_id: &str, version_id: &str) -> Result<()> {
        let now_ms = system_now_ms();
        self.send(move |reply| Request::ApproveImage {
            version_id: version_id.to_string(),
            workspace_id: workspace_id.to_string(),
            now_ms,
            reply,
        })
    }

    pub fn is_image_approved(&self, version_id: &str) -> Result<bool> {
        let conn = self.open_read_connection()?;
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM image_approvals WHERE version_id = ?1",
            params![version_id],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let now_ms = system_now_ms();
        self.send(move |reply| Request::SetSetting {
            key: key.to_string(),
            value: value.to_string(),
            now_ms,
            reply,
        })
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.open_read_connection()?;
        conn.query_row(
            "SELECT value FROM app_settings WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// LLM token totals recorded separately from GPU attempts:
    /// `(per-conversation tokens, per-job tokens)` for the given job.
    pub fn llm_token_totals(&self, workspace_id: &str, job_id: Option<&str>) -> Result<(i64, i64)> {
        let conn = self.open_read_connection()?;
        let conversation: i64 = conn.query_row(
            "SELECT COALESCE(SUM(amount), 0) FROM usage \
             WHERE workspace_id = ?1 AND kind = 'llm_tokens' AND unit = 'tokens'",
            params![workspace_id],
            |row| row.get(0),
        )?;
        let job = match job_id {
            Some(id) => {
                let total: i64 = conn.query_row(
                    "SELECT COALESCE(SUM(amount), 0) FROM usage \
                     WHERE job_id = ?1 AND kind = 'llm_tokens' AND unit = 'tokens'",
                    params![id],
                    |row| row.get(0),
                )?;
                total
            }
            None => 0,
        };
        Ok((conversation, job))
    }

    /// Current schema version (`PRAGMA user_version`).
    pub fn schema_version(&self) -> Result<i64> {
        let conn = self.open_read_connection()?;
        conn.query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(StoreError::from)
    }
}

fn row_to_profile(row: &rusqlite::Row<'_>) -> rusqlite::Result<ConnectionProfile> {
    Ok(ConnectionProfile {
        id: row.get(0)?,
        label: row.get(1)?,
        kind: row.get(2)?,
        base_url: row.get(3)?,
        model_id: row.get(4)?,
        adapter: row.get(5)?,
        options_json: row.get(6)?,
        created_at_ms: row.get(7)?,
        updated_at_ms: row.get(8)?,
    })
}

fn row_to_catalog_model(row: &rusqlite::Row<'_>) -> rusqlite::Result<CatalogModel> {
    Ok(CatalogModel {
        profile_id: row.get(0)?,
        model_id: row.get(1)?,
        vision_capable: row.get::<_, i64>(2)? != 0,
        source: row.get(3)?,
    })
}

fn row_to_asset(row: &rusqlite::Row<'_>) -> rusqlite::Result<Asset> {
    Ok(Asset {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        name: row.get(2)?,
        created_at_ms: row.get(3)?,
    })
}

fn row_to_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobRow> {
    Ok(JobRow {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        tool_id: row.get(2)?,
        status: row.get(3)?,
        lease_token: row.get(4)?,
        lease_expires_at: row.get(5)?,
        input_version_id: row.get(6)?,
        result_version_id: row.get(7)?,
        submission_unknown: row.get::<_, i64>(8)? != 0,
        external_job_id: row.get(9)?,
        attempt: row.get(10)?,
        max_attempts: row.get(11)?,
        next_retry_at: row.get(12)?,
        last_error: row.get(13)?,
        params_json: row.get(14)?,
        created_at_ms: row.get(15)?,
        updated_at_ms: row.get(16)?,
        revision: row.get(17)?,
    })
}

fn log_change(
    conn: &Connection,
    entity: &str,
    entity_id: &str,
    op: &str,
    now_ms: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO change_log (entity, entity_id, op, created_at) \
         VALUES (?1, ?2, ?3, ?4)",
        params![entity, entity_id, op, now_ms],
    )?;
    Ok(())
}

fn insert_job_row(conn: &Connection, row: &JobRow, op: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO jobs (id, workspace_id, tool_id, status, lease_token, \
         lease_expires_at, input_version_id, result_version_id, \
         submission_unknown, external_job_id, attempt, max_attempts, \
         next_retry_at, last_error, params_json, created_at, updated_at, revision) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
        params![
            row.id,
            row.workspace_id,
            row.tool_id,
            row.status,
            row.lease_token,
            row.lease_expires_at,
            row.input_version_id,
            row.result_version_id,
            i64::from(row.submission_unknown),
            row.external_job_id,
            row.attempt,
            row.max_attempts,
            row.next_retry_at,
            row.last_error,
            row.params_json,
            row.created_at_ms,
            row.updated_at_ms,
            row.revision,
        ],
    )?;
    log_change(conn, "job", &row.id, op, row.updated_at_ms)?;
    Ok(())
}

fn update_job_row(conn: &Connection, row: &JobRow) -> Result<()> {
    let changed = conn.execute(
        "UPDATE jobs SET status = ?2, lease_token = ?3, lease_expires_at = ?4, \
         result_version_id = ?5, submission_unknown = ?6, external_job_id = ?7, \
         attempt = ?8, next_retry_at = ?9, last_error = ?10, updated_at = ?11, \
         revision = revision + 1 \
         WHERE id = ?1",
        params![
            row.id,
            row.status,
            row.lease_token,
            row.lease_expires_at,
            row.result_version_id,
            i64::from(row.submission_unknown),
            row.external_job_id,
            row.attempt,
            row.next_retry_at,
            row.last_error,
            row.updated_at_ms,
        ],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound(format!("job {}", row.id)));
    }
    log_change(conn, "job", &row.id, "update", row.updated_at_ms)?;
    Ok(())
}

/// Conditional job update (see `Store::update_job_transition`).
/// Runs on the single writer connection, so the predicate check
/// and the rewrite are atomic with respect to every other write.
fn update_job_transition_row(
    conn: &mut Connection,
    row: &JobRow,
    expected_status: &str,
    expected_token: Option<&str>,
    expected_revision: i64,
    require_unexpired: bool,
    clock: &dyn Clock,
) -> rusqlite::Result<bool> {
    // The conditional update and its change-log entry commit
    // together: a failed log insert rolls the update back, so the
    // caller (e.g. cancel) can retry against the unchanged row.
    // The lease-expiry time is read from the clock only after the
    // write transaction begins, so queued requests are judged at
    // the moment they are applied, not when the caller queued them.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let unexpired_at = if require_unexpired {
        Some(clock.now_ms())
    } else {
        None
    };
    let changed = tx.execute(
        "UPDATE jobs SET status = ?2, lease_token = ?3, lease_expires_at = ?4, \
         result_version_id = ?5, submission_unknown = ?6, external_job_id = ?7, \
         attempt = ?8, next_retry_at = ?9, last_error = ?10, updated_at = ?11, \
         revision = revision + 1 \
         WHERE id = ?1 AND status = ?12 AND revision = ?13 \
         AND lease_token IS ?14 \
         AND (?15 IS NULL OR lease_expires_at IS NULL OR lease_expires_at > ?15)",
        params![
            row.id,
            row.status,
            row.lease_token,
            row.lease_expires_at,
            row.result_version_id,
            i64::from(row.submission_unknown),
            row.external_job_id,
            row.attempt,
            row.next_retry_at,
            row.last_error,
            row.updated_at_ms,
            expected_status,
            expected_revision,
            expected_token,
            unexpired_at,
        ],
    )?;
    if changed > 0 {
        log_change(&tx, "job", &row.id, "update", row.updated_at_ms)?;
    }
    tx.commit()?;
    Ok(changed > 0)
}

/// One transaction: verify the running job's lease, insert the new
/// version, and mark the job succeeded with it. `Ok(None)` (lease
/// mismatch/expiry/not running) writes nothing.
fn publish_version_in_writer(
    conn: &mut Connection,
    new_version: &NewVersion,
    job_id: &str,
    lease_token: &str,
    clock: &dyn Clock,
) -> Result<Option<(AssetVersion, JobRow)>> {
    // IMMEDIATE takes the write lock before the lease is read, so
    // a cancel committed between the lease check and the publish
    // cannot slip in and then be overwritten with a success: the
    // lease query and the publish run in this one transaction.
    // The expiry time is read from the clock inside it, at apply
    // time, and the completed job row is read back in the same
    // transaction so callers never need a separate follow-up read.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now_ms = clock.now_ms();
    let lease_row: Option<(String, Option<String>, Option<i64>)> = tx
        .query_row(
            "SELECT status, lease_token, lease_expires_at FROM jobs WHERE id = ?1",
            params![job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((status, current_token, expires)) = lease_row else {
        return Ok(None);
    };
    let lease_valid = status == "running"
        && current_token.as_deref() == Some(lease_token)
        && expires.is_none_or(|expires| now_ms < expires);
    if !lease_valid {
        return Ok(None);
    }
    let mut version = create_version_in_writer(&tx, new_version)?;
    tx.execute(
        "UPDATE jobs SET status = 'succeeded', result_version_id = ?2, \
         lease_token = NULL, lease_expires_at = NULL, submission_unknown = 0, \
         next_retry_at = NULL, last_error = NULL, updated_at = ?3, \
         revision = revision + 1 \
         WHERE id = ?1",
        params![job_id, version.id, now_ms],
    )?;
    log_change(&tx, "job", job_id, "update", now_ms)?;
    let job_row: JobRow = tx.query_row(
        "SELECT id, workspace_id, tool_id, status, lease_token, \
         lease_expires_at, input_version_id, result_version_id, \
         submission_unknown, external_job_id, attempt, max_attempts, \
         next_retry_at, last_error, params_json, created_at, updated_at, revision \
         FROM jobs WHERE id = ?1",
        params![job_id],
        row_to_job,
    )?;
    tx.commit()?;
    // A successfully published version is delivered: its own
    // generation job completed with it as the result.
    version.delivered = true;
    Ok(Some((version, job_row)))
}

fn writer_loop(db_path: PathBuf, rx: Receiver<Request>, ready: SyncSender<Result<()>>) {
    let mut conn = match open_writer_connection(&db_path) {
        Ok(conn) => conn,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    if let Err(e) = run_migrations(&mut conn) {
        let _ = ready.send(Err(e));
        return;
    }
    let _ = ready.send(Ok(()));
    // Blob files live under the store root, next to the database file.
    let blob_root = db_path.parent().map(Path::to_path_buf).unwrap_or_default();

    while let Ok(request) = rx.recv() {
        match request {
            Request::CreateWorkspace {
                id,
                title,
                now_ms,
                reply,
            } => {
                let result = conn
                    .execute(
                        "INSERT INTO workspaces (id, title, created_at, updated_at) \
                         VALUES (?1, ?2, ?3, ?4)",
                        params![id, title, now_ms, now_ms],
                    )
                    .and_then(|_| log_change(&conn, "workspace", &id, "create", now_ms))
                    .map(|()| Workspace {
                        id: id.clone(),
                        title: title.clone(),
                        created_at_ms: now_ms,
                        updated_at_ms: now_ms,
                        message_count: 0,
                        image_card_count: 0,
                    })
                    .map_err(StoreError::from);
                let _ = reply.send(result);
            }
            Request::RenameWorkspace {
                id,
                title,
                now_ms,
                reply,
            } => {
                // Update, log entry and result query in one
                // transaction: any failure rolls the title change
                // back with it instead of leaving it applied.
                let result: Result<Workspace> = (|| {
                    let tx = conn.transaction()?;
                    let updated = tx.execute(
                        "UPDATE workspaces SET title = ?2, updated_at = ?3 WHERE id = ?1",
                        params![id, title, now_ms],
                    )?;
                    if updated == 0 {
                        return Err(StoreError::NotFound(format!("workspace {id}")));
                    }
                    log_change(&tx, "workspace", &id, "rename", now_ms)?;
                    let (created_at_ms, message_count, image_card_count): (i64, i64, i64) = tx
                        .query_row(
                            "SELECT created_at, \
                             (SELECT COUNT(*) FROM messages WHERE workspace_id = workspaces.id), \
                             (SELECT COUNT(*) FROM image_cards WHERE workspace_id = workspaces.id) \
                             FROM workspaces WHERE id = ?1",
                            params![id],
                            |row| {
                                Ok((
                                    row.get::<_, i64>(0)?,
                                    row.get::<_, i64>(1)?,
                                    row.get::<_, i64>(2)?,
                                ))
                            },
                        )?;
                    tx.commit()?;
                    Ok(Workspace {
                        id: id.clone(),
                        title: title.clone(),
                        created_at_ms,
                        updated_at_ms: now_ms,
                        message_count,
                        image_card_count,
                    })
                })();
                let _ = reply.send(result);
            }
            Request::DeleteWorkspace { id, now_ms, reply } => {
                let result: Result<bool> = (|| -> Result<bool> {
                    let mut removed_blobs: Vec<String> = Vec::new();
                    let tx = conn.transaction()?;
                    let exists: i64 = tx.query_row(
                        "SELECT COUNT(*) FROM workspaces WHERE id = ?1",
                        params![id],
                        |row| row.get(0),
                    )?;
                    if exists == 0 {
                        return Ok(false);
                    }
                    // Blob hashes this chat's versions use, checked after
                    // the versions go: only those no other chat uses are
                    // dropped (content-addressed blobs may be shared).
                    let candidates: Vec<String> = {
                        let mut stmt = tx.prepare(
                            "SELECT DISTINCT blob_hash FROM asset_versions \
                             WHERE workspace_id = ?1",
                        )?;
                        let rows = stmt.query_map(params![id], |row| row.get::<_, String>(0))?;
                        rows.collect::<std::result::Result<Vec<_>, _>>()?
                    };
                    tx.execute(
                        "DELETE FROM exports WHERE version_id IN \
                         (SELECT id FROM asset_versions WHERE workspace_id = ?1)",
                        params![id],
                    )?;
                    tx.execute(
                        "DELETE FROM image_approvals WHERE workspace_id = ?1",
                        params![id],
                    )?;
                    tx.execute(
                        "DELETE FROM image_cards WHERE workspace_id = ?1",
                        params![id],
                    )?;
                    tx.execute("DELETE FROM briefs WHERE workspace_id = ?1", params![id])?;
                    tx.execute("DELETE FROM messages WHERE workspace_id = ?1", params![id])?;
                    tx.execute("DELETE FROM usage WHERE workspace_id = ?1", params![id])?;
                    tx.execute("DELETE FROM jobs WHERE workspace_id = ?1", params![id])?;
                    // Versions point at their parent version: delete the
                    // leaves first so the self-reference stays valid.
                    loop {
                        let deleted = tx.execute(
                            "DELETE FROM asset_versions WHERE workspace_id = ?1 AND NOT EXISTS \
                             (SELECT 1 FROM asset_versions child \
                              WHERE child.parent_version_id = asset_versions.id)",
                            params![id],
                        )?;
                        if deleted == 0 {
                            break;
                        }
                    }
                    tx.execute("DELETE FROM assets WHERE workspace_id = ?1", params![id])?;
                    for hash in &candidates {
                        let still_used: i64 = tx.query_row(
                            "SELECT COUNT(*) FROM asset_versions WHERE blob_hash = ?1",
                            params![hash],
                            |row| row.get(0),
                        )?;
                        if still_used == 0 {
                            tx.execute("DELETE FROM blobs WHERE hash = ?1", params![hash])?;
                            removed_blobs.push(hash.clone());
                        }
                    }
                    tx.execute("DELETE FROM workspaces WHERE id = ?1", params![id])?;
                    log_change(&tx, "workspace", &id, "delete", now_ms)?;
                    tx.commit()?;
                    // Blob files are removed only after the rows commit:
                    // a failed transaction never loses a file.
                    for hash in &removed_blobs {
                        let dir = blob_root.join("assets").join(hash);
                        let _ = fs::remove_file(dir.join("blob.glb"));
                        let _ = fs::remove_dir(&dir);
                    }
                    Ok(true)
                })();
                let _ = reply.send(result);
            }
            Request::CreateAsset {
                id,
                workspace_id,
                name,
                now_ms,
                reply,
            } => {
                let result = conn
                    .execute(
                        "INSERT INTO assets (id, workspace_id, name, created_at) \
                         VALUES (?1, ?2, ?3, ?4)",
                        params![id, workspace_id, name, now_ms],
                    )
                    .and_then(|_| log_change(&conn, "asset", &id, "create", now_ms))
                    .map(|()| Asset {
                        id: id.clone(),
                        workspace_id: workspace_id.clone(),
                        name: name.clone(),
                        created_at_ms: now_ms,
                    })
                    .map_err(StoreError::from);
                let _ = reply.send(result);
            }
            Request::InsertBlobRow {
                hash,
                byte_len,
                now_ms,
                reply,
            } => {
                let result = conn
                    .execute(
                        "INSERT OR IGNORE INTO blobs (hash, byte_len, created_at) \
                         VALUES (?1, ?2, ?3)",
                        params![hash, byte_len, now_ms],
                    )
                    .map(|_| ())
                    .map_err(StoreError::from);
                let _ = reply.send(result);
            }
            Request::DeleteAssetIfEmpty { id, now_ms, reply } => {
                let result: Result<bool> = (|| -> Result<bool> {
                    // Delete and log insert commit together; a
                    // failed log rolls the deletion back. Assets
                    // with versions match no row (the no-op case).
                    let tx = conn.transaction()?;
                    let deleted = tx.execute(
                        "DELETE FROM assets WHERE id = ?1 AND NOT EXISTS \
                         (SELECT 1 FROM asset_versions WHERE asset_id = ?1)",
                        params![id],
                    )?;
                    if deleted > 0 {
                        log_change(&tx, "asset", &id, "delete", now_ms)?;
                    }
                    tx.commit()?;
                    Ok(deleted > 0)
                })();
                let _ = reply.send(result);
            }
            Request::CreateVersion { new_version, reply } => {
                let result = create_version_in_writer(&conn, &new_version);
                let _ = reply.send(result);
            }
            Request::InsertJob { row, reply } => {
                let result = insert_job_row(&conn, &row, "create");
                let _ = reply.send(result);
            }
            Request::UpdateJob { row, reply } => {
                let result = update_job_row(&conn, &row);
                let _ = reply.send(result);
            }
            Request::UpdateJobTransition {
                row,
                expected_status,
                expected_token,
                expected_revision,
                require_unexpired,
                clock,
                reply,
            } => {
                let result = update_job_transition_row(
                    &mut conn,
                    &row,
                    &expected_status,
                    expected_token.as_deref(),
                    expected_revision,
                    require_unexpired,
                    clock.as_ref(),
                )
                .map_err(StoreError::from);
                let _ = reply.send(result);
            }
            Request::PublishVersion {
                new_version,
                job_id,
                lease_token,
                clock,
                reply,
            } => {
                let result = publish_version_in_writer(
                    &mut conn,
                    &new_version,
                    &job_id,
                    &lease_token,
                    clock.as_ref(),
                );
                let _ = reply.send(result);
            }
            Request::InsertExport {
                id,
                version_id,
                path,
                byte_len,
                now_ms,
                reply,
            } => {
                // Row + change-log commit atomically: an error here
                // means nothing was recorded (the caller may remove
                // the file it just wrote, knowing no row points at it).
                let result = (|| -> rusqlite::Result<ExportRecord> {
                    let tx = conn.transaction()?;
                    tx.execute(
                        "INSERT INTO exports (id, version_id, path, byte_len, created_at) \
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![id, version_id, path, byte_len, now_ms],
                    )?;
                    log_change(&tx, "export", &id, "create", now_ms)?;
                    tx.commit()?;
                    Ok(ExportRecord {
                        id: id.clone(),
                        version_id: version_id.clone(),
                        path: path.clone(),
                        byte_len,
                        created_at_ms: now_ms,
                    })
                })()
                .map_err(StoreError::from);
                let _ = reply.send(result);
            }
            Request::InsertUsage {
                workspace_id,
                job_id,
                tool_id,
                kind,
                amount,
                unit,
                now_ms,
                reply,
            } => {
                let result = conn
                    .execute(
                        "INSERT INTO usage (workspace_id, job_id, tool_id, kind, amount, unit, created_at) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![workspace_id, job_id, tool_id, kind, amount, unit, now_ms],
                    )
                    .map(|_| ())
                    .map_err(StoreError::from);
                let _ = reply.send(result);
            }
            Request::UpsertProfile {
                profile,
                now_ms,
                reply,
            } => {
                // Row write and change-log insert commit or roll
                // back together: an error therefore always means
                // the profile update did not commit (callers'
                // key-restore compensation relies on that).
                let result: Result<ConnectionProfile> = (|| {
                    let tx = conn.transaction()?;
                    tx.execute(
                        "INSERT INTO connection_profiles \
                         (id, label, kind, base_url, model_id, adapter, options_json, created_at, updated_at) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
                         ON CONFLICT(id) DO UPDATE SET label = excluded.label, \
                         kind = excluded.kind, base_url = excluded.base_url, \
                         model_id = excluded.model_id, adapter = excluded.adapter, \
                         options_json = excluded.options_json, updated_at = excluded.updated_at",
                        params![
                            profile.id,
                            profile.label,
                            profile.kind,
                            profile.base_url,
                            profile.model_id,
                            profile.adapter,
                            profile.options_json,
                            profile.created_at_ms,
                            profile.updated_at_ms,
                        ],
                    )?;
                    log_change(&tx, "connection_profile", &profile.id, "upsert", now_ms)?;
                    tx.commit()?;
                    Ok(profile.clone())
                })();
                let _ = reply.send(result);
            }
            Request::UpdateProfileModel {
                profile_id,
                model_id,
                now_ms,
                reply,
            } => {
                // One transaction: catalog membership is verified
                // and only model_id + updated_at change on the
                // current row. No row updated (profile gone or
                // model unlisted) rolls back to `Ok(None)` and
                // never recreates the profile.
                let result: Result<Option<ConnectionProfile>> = (|| {
                    let tx = conn.transaction()?;
                    let changed = tx.execute(
                        "UPDATE connection_profiles SET model_id = ?2, updated_at = ?3 \
                         WHERE id = ?1 AND EXISTS \
                         (SELECT 1 FROM catalog_models \
                          WHERE profile_id = ?1 AND model_id = ?2)",
                        params![profile_id, model_id, now_ms],
                    )?;
                    if changed == 0 {
                        return Ok(None);
                    }
                    log_change(
                        &tx,
                        "connection_profile",
                        &profile_id,
                        "update_model",
                        now_ms,
                    )?;
                    let updated: ConnectionProfile = tx.query_row(
                        "SELECT id, label, kind, base_url, model_id, adapter, options_json, \
                         created_at, updated_at FROM connection_profiles WHERE id = ?1",
                        params![profile_id],
                        row_to_profile,
                    )?;
                    tx.commit()?;
                    Ok(Some(updated))
                })();
                let _ = reply.send(result);
            }
            Request::DeleteProfile { id, now_ms, reply } => {
                let result: Result<()> = (|| {
                    let tx = conn.transaction()?;
                    tx.execute(
                        "DELETE FROM catalog_models WHERE profile_id = ?1",
                        params![id],
                    )?;
                    tx.execute("DELETE FROM connection_profiles WHERE id = ?1", params![id])?;
                    log_change(&tx, "connection_profile", &id, "delete", now_ms)?;
                    tx.commit()?;
                    Ok(())
                })();
                let _ = reply.send(result);
            }
            Request::ReplaceCatalog {
                profile_id,
                models,
                now_ms,
                reply,
            } => {
                // Manual-row lookup, provider-row replacement and
                // the log entry run in one transaction: readers
                // never observe a half-replaced catalog, and a
                // failed insert rolls the deletions back.
                let result: Result<()> = (|| {
                    let tx = conn.transaction()?;
                    catalog_replace(&tx, &profile_id, &models)?;
                    log_change(&tx, "catalog_model", &profile_id, "replace", now_ms)?;
                    tx.commit()?;
                    Ok(())
                })();
                let _ = reply.send(result);
            }
            Request::UpsertCatalogModel {
                model,
                now_ms,
                reply,
            } => {
                let result = catalog_insert(&conn, &model)
                    .and_then(|()| {
                        log_change(&conn, "catalog_model", &model.profile_id, "upsert", now_ms)
                    })
                    .map_err(StoreError::from);
                let _ = reply.send(result);
            }
            Request::UpsertBrief {
                workspace_id,
                brief_json,
                now_ms,
                reply,
            } => {
                let result = conn
                    .execute(
                        "INSERT INTO briefs (workspace_id, brief_json, updated_at) \
                         VALUES (?1, ?2, ?3) \
                         ON CONFLICT(workspace_id) DO UPDATE SET \
                         brief_json = excluded.brief_json, updated_at = excluded.updated_at",
                        params![workspace_id, brief_json, now_ms],
                    )
                    .and_then(|_| log_change(&conn, "brief", &workspace_id, "upsert", now_ms))
                    .map(|_| ())
                    .map_err(StoreError::from);
                let _ = reply.send(result);
            }
            Request::InsertMessage { message, reply } => {
                let result = conn
                    .execute(
                        "INSERT INTO messages (id, workspace_id, role, content, created_at) \
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![
                            message.id,
                            message.workspace_id,
                            message.role,
                            message.content,
                            message.created_at_ms
                        ],
                    )
                    .and_then(|_| {
                        log_change(
                            &conn,
                            "message",
                            &message.id,
                            "create",
                            message.created_at_ms,
                        )
                    })
                    .map(|_| ())
                    .map_err(StoreError::from);
                let _ = reply.send(result);
            }
            Request::UpsertImageCard {
                card,
                unless_newer,
                reply,
            } => {
                // Card row and change-log entry commit together: a
                // failed log write leaves the previous card in place.
                let result = (|| -> rusqlite::Result<bool> {
                    let tx = conn.transaction()?;
                    let guard = if unless_newer {
                        " WHERE image_cards.updated_at <= excluded.updated_at"
                    } else {
                        ""
                    };
                    let written = tx.execute(
                        &format!(
                            "INSERT INTO image_cards (id, workspace_id, asset_id, version_id, \
                             state, stage, progress_percent, prompt, error, created_at, \
                             updated_at) \
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
                             ON CONFLICT(id) DO UPDATE SET asset_id = excluded.asset_id, \
                             version_id = excluded.version_id, state = excluded.state, \
                             stage = excluded.stage, \
                             progress_percent = excluded.progress_percent, \
                             prompt = excluded.prompt, error = excluded.error, \
                             updated_at = excluded.updated_at{guard}"
                        ),
                        params![
                            card.id,
                            card.workspace_id,
                            card.asset_id,
                            card.version_id,
                            card.state,
                            card.stage,
                            card.progress_percent,
                            card.prompt,
                            card.error,
                            card.created_at_ms,
                            card.updated_at_ms,
                        ],
                    )?;
                    if written == 0 {
                        return Ok(false);
                    }
                    log_change(&tx, "image_card", &card.id, "upsert", card.updated_at_ms)?;
                    tx.commit()?;
                    Ok(true)
                })()
                .map_err(StoreError::from);
                let _ = reply.send(result);
            }
            Request::PersistImageVersion {
                new_version,
                card,
                reply,
            } => {
                let result: Result<AssetVersion> = (|| -> Result<AssetVersion> {
                    let tx = conn.transaction().map_err(StoreError::from)?;
                    let version = create_version_in_writer(&tx, &new_version)?;
                    tx.execute(
                        "INSERT INTO image_cards (id, workspace_id, asset_id, version_id, state, \
                         stage, progress_percent, prompt, error, created_at, updated_at) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
                         ON CONFLICT(id) DO UPDATE SET asset_id = excluded.asset_id, \
                         version_id = excluded.version_id, state = excluded.state, \
                         stage = excluded.stage, progress_percent = excluded.progress_percent, \
                         prompt = excluded.prompt, error = excluded.error, \
                         updated_at = excluded.updated_at",
                        params![
                            card.id,
                            card.workspace_id,
                            card.asset_id,
                            card.version_id,
                            card.state,
                            card.stage,
                            card.progress_percent,
                            card.prompt,
                            card.error,
                            card.created_at_ms,
                            card.updated_at_ms,
                        ],
                    )?;
                    log_change(&tx, "image_card", &card.id, "upsert", card.updated_at_ms)?;
                    tx.commit().map_err(StoreError::from)?;
                    Ok(version)
                })();
                let _ = reply.send(result);
            }
            Request::ApproveImage {
                version_id,
                workspace_id,
                now_ms,
                reply,
            } => {
                let result = conn
                    .execute(
                        "INSERT INTO image_approvals (version_id, workspace_id, approved_at) \
                         VALUES (?1, ?2, ?3) \
                         ON CONFLICT(version_id) DO UPDATE SET \
                         approved_at = excluded.approved_at",
                        params![version_id, workspace_id, now_ms],
                    )
                    .and_then(|_| {
                        log_change(&conn, "image_approval", &version_id, "upsert", now_ms)
                    })
                    .map(|_| ())
                    .map_err(StoreError::from);
                let _ = reply.send(result);
            }
            Request::SetSetting {
                key,
                value,
                now_ms,
                reply,
            } => {
                let result = conn
                    .execute(
                        "INSERT INTO app_settings (key, value, updated_at) VALUES (?1, ?2, ?3) \
                         ON CONFLICT(key) DO UPDATE SET value = excluded.value, \
                         updated_at = excluded.updated_at",
                        params![key, value, now_ms],
                    )
                    .and_then(|_| log_change(&conn, "app_setting", &key, "upsert", now_ms))
                    .map(|_| ())
                    .map_err(StoreError::from);
                let _ = reply.send(result);
            }
        }
    }
}

fn catalog_insert(conn: &Connection, model: &CatalogModel) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO catalog_models (profile_id, model_id, vision_capable, source) \
         VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT(profile_id, model_id) DO UPDATE SET \
         vision_capable = excluded.vision_capable, source = excluded.source",
        params![
            model.profile_id,
            model.model_id,
            i64::from(model.vision_capable),
            model.source,
        ],
    )?;
    Ok(())
}

fn catalog_replace(
    conn: &Connection,
    profile_id: &str,
    models: &[CatalogModel],
) -> rusqlite::Result<()> {
    // A fresh provider fetch replaces provider/builtin rows only;
    // models the user added by hand always survive — including
    // against a fetched entry with the same model id, which must
    // not overwrite the manual row's source (or it would be
    // deleted as a provider row on the next refresh).
    let manual_ids: std::collections::HashSet<String> = {
        let mut stmt = conn.prepare(
            "SELECT model_id FROM catalog_models \
             WHERE profile_id = ?1 AND source = 'manual'",
        )?;
        let rows = stmt.query_map(params![profile_id], |row| row.get::<_, String>(0))?;
        rows.collect::<std::result::Result<_, _>>()?
    };
    conn.execute(
        "DELETE FROM catalog_models WHERE profile_id = ?1 AND source != 'manual'",
        params![profile_id],
    )?;
    for model in models {
        if model.source == "manual" || manual_ids.contains(&model.model_id) {
            continue;
        }
        catalog_insert(conn, model)?;
    }
    Ok(())
}

fn create_version_in_writer(conn: &Connection, new: &NewVersion) -> Result<AssetVersion> {
    let traits_json =
        serde_json::to_string(&new.traits).map_err(|e| StoreError::Database(e.to_string()))?;
    conn.execute(
        "INSERT INTO asset_versions (id, asset_id, workspace_id, version_number, \
         parent_version_id, blob_hash, kind, mime, tool_id, job_id, params_json, \
         traits_json, byte_len, created_at) \
         VALUES (?1, ?2, ?3, \
         (SELECT COALESCE(MAX(version_number), 0) + 1 FROM asset_versions WHERE asset_id = ?2), \
         ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            new.id,
            new.asset_id,
            new.workspace_id,
            new.parent_version_id,
            new.blob_hash,
            new.kind,
            new.mime,
            new.tool_id,
            new.job_id,
            new.params_json,
            traits_json,
            new.byte_len,
            new.created_at_ms,
        ],
    )?;
    let version_number: i64 = conn.query_row(
        "SELECT version_number FROM asset_versions WHERE id = ?1",
        params![new.id],
        |row| row.get(0),
    )?;
    log_change(conn, "asset_version", &new.id, "create", new.created_at_ms)?;
    Ok(AssetVersion {
        id: new.id.clone(),
        asset_id: new.asset_id.clone(),
        workspace_id: new.workspace_id.clone(),
        version_number,
        parent_version_id: new.parent_version_id.clone(),
        blob_hash: new.blob_hash.clone(),
        kind: new.kind.clone(),
        mime: new.mime.clone(),
        tool_id: new.tool_id.clone(),
        job_id: new.job_id.clone(),
        params_json: new.params_json.clone(),
        traits: new.traits.clone(),
        byte_len: new.byte_len,
        created_at_ms: new.created_at_ms,
        path: String::new(),
        // Direct inserts (no job) are delivered by default; job-backed
        // candidates become delivered only when their job succeeds
        // (see the read-time `delivered` computation and the
        // publication path that flips this to true).
        delivered: new.job_id.is_none(),
    })
}

fn open_writer_connection(db_path: &Path) -> Result<Connection> {
    let conn = Connection::open(db_path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(conn)
}

/// Applies numbered migrations in a loop. Adding a migration means
/// adding one numbered `.sql` file and one entry in [`MIGRATIONS`].
fn run_migrations(conn: &mut Connection) -> Result<()> {
    let mut current: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    for (version, sql) in MIGRATIONS {
        if *version > current {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", *version)?;
            tx.commit()?;
            current = *version;
        }
    }
    let _ = current;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("molly-store-{tag}-{}", uuid::Uuid::new_v4()))
    }

    fn new_version(
        asset_id: &str,
        workspace_id: &str,
        blob_hash: &str,
        byte_len: i64,
    ) -> NewVersion {
        NewVersion {
            id: uuid::Uuid::new_v4().to_string(),
            asset_id: asset_id.to_string(),
            workspace_id: workspace_id.to_string(),
            parent_version_id: None,
            blob_hash: blob_hash.to_string(),
            kind: "glb".to_string(),
            mime: "model/gltf-binary".to_string(),
            tool_id: "generate".to_string(),
            job_id: None,
            params_json: "{}".to_string(),
            traits: AssetTraits {
                triangle_count: 12,
                vertex_count: 24,
                ..Default::default()
            },
            byte_len,
            created_at_ms: system_now_ms(),
        }
    }

    #[test]
    fn migrations_from_empty_are_idempotent() {
        let root = temp_root("migrations");
        let store = Store::open(root.clone()).expect("open fresh store");
        assert_eq!(store.schema_version().expect("version"), 6);
        drop(store);
        let reopened = Store::open(root.clone()).expect("reopen store");
        assert_eq!(reopened.schema_version().expect("version"), 6);
        drop(reopened);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn workspace_rename_persists_and_jobs_list_by_workspace() {
        let root = temp_root("rename");
        let store = Store::open(root.clone()).expect("open store");
        let workspace = store.create_workspace("Old name").expect("workspace");
        let renamed = store
            .rename_workspace(&workspace.id, "  New name  ")
            .expect("rename");
        assert_eq!(renamed.title, "New name");
        assert_eq!(renamed.id, workspace.id);
        assert_eq!(
            store
                .get_workspace(&workspace.id)
                .expect("get")
                .expect("row")
                .title,
            "New name"
        );
        assert!(store.rename_workspace(&workspace.id, "   ").is_err());
        assert!(store.rename_workspace("missing", "Name").is_err());

        let other = store.create_workspace("Other").expect("other");
        let mut row = JobRow {
            id: "job-1".to_string(),
            workspace_id: workspace.id.clone(),
            tool_id: "generate".to_string(),
            status: "pending".to_string(),
            lease_token: None,
            lease_expires_at: None,
            input_version_id: None,
            result_version_id: None,
            submission_unknown: false,
            external_job_id: None,
            attempt: 1,
            max_attempts: 3,
            next_retry_at: None,
            last_error: None,
            params_json: "{}".to_string(),
            created_at_ms: 10,
            updated_at_ms: 10,
            revision: 0,
        };
        store.insert_job(row.clone()).expect("insert job");
        row.id = "job-2".to_string();
        row.workspace_id = other.id.clone();
        store.insert_job(row).expect("insert other job");
        let mine = store
            .list_jobs_by_workspace(&workspace.id)
            .expect("list jobs");
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].id, "job-1");
        // Gallery-wide listings span workspaces.
        assert_eq!(
            store
                .list_all_assets_with_versions()
                .expect("all assets")
                .len(),
            0
        );
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn journal_mode_is_wal() {
        let root = temp_root("wal");
        let store = Store::open(root.clone()).expect("open store");
        let conn = store.open_read_connection().expect("read connection");
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("journal_mode");
        assert_eq!(mode.to_lowercase(), "wal");
        drop(conn);
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn delivered_flag_follows_the_completed_job_result() {
        let root = temp_root("delivered");
        let store = Store::open(root.clone()).expect("open store");
        let workspace = store.create_workspace("Test").expect("workspace");
        let asset = store.create_asset(&workspace.id, "Chest").expect("asset");
        let hash = store.store_blob(b"bytes").expect("blob");
        // Two candidates of one run: neither is delivered while the
        // job is still running, and a cancelled job (result cleared)
        // leaves both undelivered.
        let mut first = new_version(&asset.id, &workspace.id, &hash, 5);
        first.job_id = Some("job-1".to_string());
        let v1 = store.create_version(first).expect("candidate 1");
        let mut second = new_version(&asset.id, &workspace.id, &hash, 5);
        second.job_id = Some("job-1".to_string());
        second.parent_version_id = Some(v1.id.clone());
        let v2 = store.create_version(second).expect("candidate 2");
        let listed = store.list_versions(&asset.id).expect("list");
        assert!(!listed[0].delivered && !listed[1].delivered);

        // The job completes with the first candidate as its result:
        // only that version becomes the delivered default, even
        // though a later (rejected) candidate exists.
        let mut row = JobRow {
            id: "job-1".to_string(),
            workspace_id: workspace.id.clone(),
            tool_id: "generate".to_string(),
            status: "succeeded".to_string(),
            lease_token: None,
            lease_expires_at: None,
            input_version_id: None,
            result_version_id: Some(v1.id.clone()),
            submission_unknown: false,
            external_job_id: None,
            attempt: 1,
            max_attempts: 3,
            next_retry_at: None,
            last_error: None,
            params_json: "{}".to_string(),
            created_at_ms: 10,
            updated_at_ms: 10,
            revision: 0,
        };
        store.insert_job(row.clone()).expect("insert job");
        let listed = store.list_versions(&asset.id).expect("list");
        assert!(listed[0].delivered, "completed result is delivered");
        assert!(!listed[1].delivered, "later rejected candidate is not");
        assert_eq!(listed[1].id, v2.id);

        // A directly stored version (no job) counts as delivered.
        let direct = store
            .create_version(new_version(&asset.id, &workspace.id, &hash, 5))
            .expect("direct version");
        let read = store.get_version(&direct.id).expect("read").expect("row");
        assert!(read.delivered);

        // Cancelling the run clears its result: nothing from it is
        // delivered any more.
        row.status = "cancelled".to_string();
        row.result_version_id = None;
        store.update_job(&row).expect("cancel job");
        let listed = store.list_versions(&asset.id).expect("list");
        assert!(!listed[0].delivered && !listed[1].delivered);
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn versions_are_immutable_and_sequential() {
        let root = temp_root("immutable");
        let store = Store::open(root.clone()).expect("open store");
        let workspace = store.create_workspace("Test").expect("workspace");
        let asset = store.create_asset(&workspace.id, "Chest").expect("asset");
        let hash1 = store.store_blob(b"first-bytes").expect("blob 1");
        let v1 = store
            .create_version(new_version(&asset.id, &workspace.id, &hash1, 11))
            .expect("version 1");
        assert_eq!(v1.version_number, 1);

        let hash2 = store.store_blob(b"second-bytes!").expect("blob 2");
        let mut second = new_version(&asset.id, &workspace.id, &hash2, 13);
        second.parent_version_id = Some(v1.id.clone());
        let v2 = store.create_version(second).expect("version 2");
        assert_eq!(v2.version_number, 2);
        assert_eq!(v2.parent_version_id.as_deref(), Some(v1.id.as_str()));

        // The first version still points at its original bytes.
        let still = store
            .get_version(&v1.id)
            .expect("get v1")
            .expect("v1 exists");
        assert_eq!(still.blob_hash, hash1);
        assert_eq!(store.read_blob(&hash1).expect("read"), b"first-bytes");

        // The database itself refuses to rewrite history.
        let conn = store.open_read_connection().expect("read connection");
        let update = conn.execute(
            "UPDATE asset_versions SET blob_hash = ?1 WHERE id = ?2",
            params![hash2, v1.id],
        );
        assert!(update.is_err(), "UPDATE of a version must be refused");
        drop(conn);
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn blobs_are_deduplicated_by_hash() {
        let root = temp_root("dedup");
        let store = Store::open(root.clone()).expect("open store");
        let h1 = store.store_blob(b"same-content").expect("store 1");
        let h2 = store.store_blob(b"same-content").expect("store 2");
        assert_eq!(h1, h2);
        assert_eq!(store.blob_count().expect("count"), 1);
        let asset_dirs = fs::read_dir(root.join("assets"))
            .expect("assets dir")
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir())
            .count();
        assert_eq!(asset_dirs, 1);
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_writes_all_land_through_the_writer() {
        let root = temp_root("concurrent");
        let store = Store::open(root.clone()).expect("open store");
        let mut handles = Vec::new();
        for i in 0..8 {
            let store = store.clone();
            handles.push(std::thread::spawn(move || {
                let workspace = store
                    .create_workspace(&format!("ws-{i}"))
                    .expect("create workspace");
                let asset = store
                    .create_asset(&workspace.id, "Box")
                    .expect("create asset");
                let hash = store
                    .store_blob(format!("bytes-{i}").as_bytes())
                    .expect("blob");
                store
                    .create_version(new_version(&asset.id, &workspace.id, &hash, 7))
                    .expect("create version");
            }));
        }
        for handle in handles {
            handle.join().expect("writer thread panicked");
        }
        assert_eq!(store.list_workspaces().expect("list").len(), 8);
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reopening_sees_same_assets() {
        let root = temp_root("reopen");
        let (workspace_id, version_id) = {
            let store = Store::open(root.clone()).expect("open store");
            let workspace = store.create_workspace("Keep").expect("workspace");
            let asset = store.create_asset(&workspace.id, "Robot").expect("asset");
            let hash = store.store_blob(b"robot-bytes").expect("blob");
            let version = store
                .create_version(new_version(&asset.id, &workspace.id, &hash, 11))
                .expect("version");
            (workspace.id.clone(), version.id.clone())
        };
        let store = Store::open(root.clone()).expect("reopen");
        let bundles = store
            .list_assets_with_versions(&workspace_id)
            .expect("list bundles");
        assert_eq!(bundles.len(), 1);
        assert_eq!(bundles[0].versions.len(), 1);
        assert_eq!(bundles[0].versions[0].id, version_id);
        assert_eq!(bundles[0].versions[0].traits.triangle_count, 12);
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn profiles_and_catalog_persist_and_manual_models_survive_replace() {
        let root = temp_root("profiles");
        let store = Store::open(root.clone()).expect("open store");
        let profile = ConnectionProfile {
            id: "p1".to_string(),
            label: "Chat".to_string(),
            kind: "chat".to_string(),
            base_url: "http://localhost:1234/v1".to_string(),
            model_id: None,
            adapter: "protocol".to_string(),
            options_json: String::new(),
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
        };
        store.upsert_profile(profile).expect("upsert");
        store
            .upsert_catalog_model(CatalogModel {
                profile_id: "p1".to_string(),
                model_id: "mine".to_string(),
                vision_capable: true,
                source: "manual".to_string(),
            })
            .expect("manual");
        store
            .upsert_catalog_model(CatalogModel {
                profile_id: "p1".to_string(),
                model_id: "vision-a".to_string(),
                vision_capable: true,
                source: "provider".to_string(),
            })
            .expect("provider");
        store
            .replace_catalog(
                "p1",
                vec![CatalogModel {
                    profile_id: "p1".to_string(),
                    model_id: "vision-b".to_string(),
                    vision_capable: true,
                    source: "provider".to_string(),
                }],
            )
            .expect("replace");
        let catalog = store.list_catalog("p1").expect("catalog");
        let ids: Vec<&str> = catalog.iter().map(|m| m.model_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["mine", "vision-b"],
            "manual survives, stale provider row replaced"
        );

        // A fetched entry reusing a manual model id must not claim
        // the manual row (which would lose its protection), and a
        // second refresh omitting it must still keep it.
        store
            .replace_catalog(
                "p1",
                vec![
                    CatalogModel {
                        profile_id: "p1".to_string(),
                        model_id: "mine".to_string(),
                        vision_capable: false,
                        source: "provider".to_string(),
                    },
                    CatalogModel {
                        profile_id: "p1".to_string(),
                        model_id: "vision-c".to_string(),
                        vision_capable: true,
                        source: "provider".to_string(),
                    },
                ],
            )
            .expect("replace overlapping");
        let catalog = store.list_catalog("p1").expect("catalog");
        let mine = catalog
            .iter()
            .find(|m| m.model_id == "mine")
            .expect("manual row kept");
        assert_eq!(
            mine.source, "manual",
            "fetched overlap must not claim the manual row"
        );
        assert!(
            mine.vision_capable,
            "manual row is not overwritten by the fetch"
        );
        store
            .replace_catalog(
                "p1",
                vec![CatalogModel {
                    profile_id: "p1".to_string(),
                    model_id: "vision-d".to_string(),
                    vision_capable: true,
                    source: "provider".to_string(),
                }],
            )
            .expect("replace omitting manual");
        let catalog = store.list_catalog("p1").expect("catalog");
        let ids: Vec<&str> = catalog.iter().map(|m| m.model_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["mine", "vision-d"],
            "manual row survives both refreshes"
        );

        store.delete_profile("p1").expect("delete");
        assert!(store.list_profiles().expect("list").is_empty());
        assert!(store.list_catalog("p1").expect("catalog").is_empty());
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn messages_keep_insertion_order_for_equal_timestamps() {
        let root = temp_root("msg-order");
        let workspace_id = {
            let store = Store::open(root.clone()).expect("open store");
            let workspace = store.create_workspace("Chat").expect("workspace");
            for i in 0..24 {
                store
                    .insert_message(&workspace.id, "user", &format!("message-{i}"))
                    .expect("insert");
            }
            workspace.id
        };
        // Reopen: order must be insertion order, not UUID order
        // (many inserts share the same created_at millisecond).
        let store = Store::open(root.clone()).expect("reopen");
        let messages = store.list_messages(&workspace_id).expect("messages");
        let contents: Vec<&str> = messages.iter().map(|m| m.content.as_str()).collect();
        let expected: Vec<String> = (0..24).map(|i| format!("message-{i}")).collect();
        let expected_refs: Vec<&str> = expected.iter().map(String::as_str).collect();
        assert_eq!(contents, expected_refs);
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_conditional_card_write_never_overwrites_a_newer_one() {
        let root = temp_root("card-unless-newer");
        let store = Store::open(root.clone()).expect("open store");
        let workspace = store.create_workspace("Chat").expect("workspace");
        let mut card = ImageCard {
            id: "card-1".to_string(),
            workspace_id: workspace.id.clone(),
            asset_id: None,
            version_id: None,
            state: "creating".to_string(),
            stage: "Creating reference image".to_string(),
            progress_percent: None,
            prompt: "a chest".to_string(),
            error: None,
            created_at_ms: 1_000,
            updated_at_ms: 3_000,
        };
        store.upsert_image_card(&card).expect("newer creating");
        let mut stale = card.clone();
        stale.state = "failed".to_string();
        stale.updated_at_ms = 2_000;
        assert!(!store.upsert_image_card_unless_newer(&stale).expect("skip"));
        let stored = store.get_image_card("card-1").expect("read").expect("card");
        assert_eq!(stored.state, "creating");
        card.state = "failed".to_string();
        card.updated_at_ms = 4_000;
        assert!(store.upsert_image_card_unless_newer(&card).expect("write"));
        let stored = store.get_image_card("card-1").expect("read").expect("card");
        assert_eq!(stored.state, "failed");
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn only_one_copy_holds_the_instance_lock() {
        let root = temp_root("instance-lock");
        let store = Store::open(root.clone()).expect("open store");
        let first = store
            .claim_instance_lock()
            .expect("lock")
            .expect("first claim");
        assert!(
            store.claim_instance_lock().expect("lock").is_none(),
            "second copy refused"
        );
        drop(first);
        assert!(
            store.claim_instance_lock().expect("lock").is_some(),
            "free again once released"
        );
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cards_left_creating_at_startup_are_marked_interrupted() {
        let root = temp_root("card-interrupted");
        let store = Store::open(root.clone()).expect("open store");
        let workspace = store.create_workspace("Chat").expect("workspace");
        let card = |id: &str, state: &str| ImageCard {
            id: id.to_string(),
            workspace_id: workspace.id.clone(),
            asset_id: Some("asset-1".to_string()),
            version_id: Some("version-1".to_string()),
            state: state.to_string(),
            stage: "Creating reference image".to_string(),
            progress_percent: Some(40),
            prompt: "a chest".to_string(),
            error: None,
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
        };
        store.upsert_image_card(&card("a", "creating")).expect("a");
        store.upsert_image_card(&card("b", "ready")).expect("b");
        // A card written after the cut-off (this run's own work) stays.
        let late = ImageCard {
            updated_at_ms: 9_000,
            ..card("c", "creating")
        };
        store.upsert_image_card(&late).expect("c");
        assert_eq!(
            store
                .fail_interrupted_image_cards(5_000, 5_000)
                .expect("recover"),
            1
        );
        let c = store.get_image_card("c").expect("read").expect("c");
        assert_eq!(c.state, "creating");
        let cards = store.list_image_cards(&workspace.id).expect("cards");
        let a = cards.iter().find(|c| c.id == "a").expect("a");
        assert_eq!(a.state, "failed");
        assert_eq!(a.error.as_deref(), Some(INTERRUPTED_PICTURE));
        assert_eq!(a.version_id.as_deref(), Some("version-1"));
        assert_eq!(
            cards.iter().find(|c| c.id == "b").expect("b").state,
            "ready"
        );
        assert_eq!(
            store
                .fail_interrupted_image_cards(6_000, 6_000)
                .expect("again"),
            0
        );
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_card_update_whose_log_entry_fails_keeps_the_previous_card() {
        let root = temp_root("card-atomic");
        let store = Store::open(root.clone()).expect("open store");
        let workspace = store.create_workspace("Chat").expect("workspace");
        let ready = ImageCard {
            id: "card-1".to_string(),
            workspace_id: workspace.id.clone(),
            asset_id: Some("asset-1".to_string()),
            version_id: Some("version-1".to_string()),
            state: "ready".to_string(),
            stage: "Done".to_string(),
            progress_percent: None,
            prompt: "a chest".to_string(),
            error: None,
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
        };
        store.upsert_image_card(&ready).expect("ready card");
        // Make the next change-log write fail, as a full disk would.
        let side = store.open_read_connection().expect("side connection");
        side.execute_batch(
            "CREATE TRIGGER fail_card_log BEFORE INSERT ON change_log \
             WHEN NEW.entity = 'image_card' \
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )
        .expect("trigger");
        let mut creating = ready.clone();
        creating.state = "creating".to_string();
        creating.updated_at_ms = 2_000;
        assert!(store.upsert_image_card(&creating).is_err());
        let cards = store.list_image_cards(&workspace.id).expect("cards");
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].state, "ready");
        drop(side);
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn conversation_tables_persist_across_reopen() {
        let root = temp_root("conversation");
        let workspace_id = {
            let store = Store::open(root.clone()).expect("open store");
            let workspace = store.create_workspace("Chat").expect("workspace");
            store
                .upsert_brief_json(&workspace.id, "{\"title\":\"Chest\"}")
                .expect("brief");
            store
                .insert_message(&workspace.id, "user", "make a chest")
                .expect("user msg");
            store
                .insert_message(&workspace.id, "assistant", "here is the brief")
                .expect("assistant msg");
            store
                .upsert_image_card(&ImageCard {
                    id: "card-1".to_string(),
                    workspace_id: workspace.id.clone(),
                    asset_id: None,
                    version_id: None,
                    state: "creating".to_string(),
                    stage: "Creating reference image".to_string(),
                    progress_percent: None,
                    prompt: "a chest".to_string(),
                    error: None,
                    created_at_ms: 1_000,
                    updated_at_ms: 1_000,
                })
                .expect("card");
            store
                .approve_image_version(&workspace.id, "version-9")
                .expect("approve");
            store
                .set_setting("llm_token_budget", "5000")
                .expect("setting");
            assert!(store.is_image_approved("version-9").expect("approved"));
            workspace.id.clone()
        };
        let store = Store::open(root.clone()).expect("reopen");
        assert_eq!(
            store.get_brief_json(&workspace_id).expect("brief"),
            Some("{\"title\":\"Chest\"}".to_string())
        );
        let messages = store.list_messages(&workspace_id).expect("messages");
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, "user");
        let cards = store.list_image_cards(&workspace_id).expect("cards");
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].state, "creating");
        assert!(store.is_image_approved("version-9").expect("approved"));
        assert_eq!(
            store.get_setting("llm_token_budget").expect("setting"),
            Some("5000".to_string())
        );
        // The sidebar hides chats that never started: counts track
        // persisted messages per workspace.
        let listed = store.list_workspaces().expect("workspaces");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].message_count, 2);
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn workspace_message_counts_start_at_zero_and_survive_rename() {
        let root = temp_root("ws-counts");
        let store = Store::open(root.clone()).expect("open store");
        let workspace = store.create_workspace("My first model").expect("workspace");
        assert_eq!(workspace.message_count, 0);
        assert_eq!(store.list_workspaces().expect("list")[0].message_count, 0);
        store
            .insert_message(&workspace.id, "user", "make a chest")
            .expect("insert");
        let renamed = store
            .rename_workspace(&workspace.id, "Treasure chest")
            .expect("rename");
        assert_eq!(renamed.title, "Treasure chest");
        assert_eq!(renamed.message_count, 1);
        assert_eq!(
            store
                .get_workspace(&workspace.id)
                .expect("get")
                .expect("workspace")
                .message_count,
            1
        );
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn workspace_image_card_count_tracks_imported_pictures() {
        let root = temp_root("ws-image-counts");
        let store = Store::open(root.clone()).expect("open store");
        let workspace = store.create_workspace("New chat").expect("workspace");
        assert_eq!(workspace.image_card_count, 0);
        store
            .upsert_image_card(&ImageCard {
                id: "card-1".to_string(),
                workspace_id: workspace.id.clone(),
                asset_id: Some("asset-1".to_string()),
                version_id: Some("version-1".to_string()),
                state: "ready".to_string(),
                stage: "Reference image ready".to_string(),
                progress_percent: None,
                prompt: String::new(),
                error: None,
                created_at_ms: 1_000,
                updated_at_ms: 1_000,
            })
            .expect("card");
        // A picture-only chat has no messages yet but still counts as
        // started, so the sidebar keeps listing it.
        let listed = store.list_workspaces().expect("list");
        assert_eq!(listed[0].message_count, 0);
        assert_eq!(listed[0].image_card_count, 1);
        assert_eq!(
            store
                .get_workspace(&workspace.id)
                .expect("get")
                .expect("workspace")
                .image_card_count,
            1
        );
        let renamed = store
            .rename_workspace(&workspace.id, "Dragon reference")
            .expect("rename");
        assert_eq!(renamed.image_card_count, 1);
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reconcile_deletes_only_empty_assets() {
        let root = temp_root("reconcile");
        let store = Store::open(root.clone()).expect("open store");
        let workspace = store.create_workspace("Test").expect("workspace");

        // An asset with no versions goes.
        let empty = store.create_asset(&workspace.id, "Empty").expect("asset");
        assert!(store.delete_asset_if_empty(&empty.id).expect("delete"));
        assert!(store.get_asset(&empty.id).expect("get").is_none());

        // An asset with a version stays.
        let kept = store.create_asset(&workspace.id, "Kept").expect("asset");
        let hash = store.store_blob(b"kept-bytes").expect("blob");
        store
            .create_version(new_version(&kept.id, &workspace.id, &hash, 10))
            .expect("version");
        assert!(!store.delete_asset_if_empty(&kept.id).expect("delete"));
        assert!(store.get_asset(&kept.id).expect("get").is_some());

        // Blobs are immutable by trigger and content-addressed: a
        // blob stored just before a later persistence failure stays
        // (deduplicated and reusable, referenced by no version) —
        // only the empty asset row is reconciled away.
        assert!(store.blob_exists(&hash));
        let orphan = store.store_blob(b"orphan-bytes").expect("orphan blob");
        assert!(store.blob_exists(&orphan));
        assert_eq!(store.blob_count().expect("count"), 2);

        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn deleting_a_workspace_removes_its_data_and_keeps_other_chats() {
        let root = temp_root("delete-workspace");
        let store = Store::open(root.clone()).expect("open store");
        let keep = store.create_workspace("Keep").expect("keep ws");
        let gone = store.create_workspace("Gone").expect("gone ws");
        store.insert_message(&gone.id, "user", "hi").expect("msg");
        store
            .insert_message(&keep.id, "user", "hello")
            .expect("msg keep");
        crate::agents::brief::save_brief(
            &store,
            &gone.id,
            &crate::agents::brief::Brief {
                title: "Chest".to_string(),
                ..Default::default()
            },
        )
        .expect("brief");

        // Two chained versions in the deleted chat; the first blob is
        // shared with the kept chat, the second is exclusive to it.
        let shared = store.store_blob(b"shared-bytes").expect("shared blob");
        let exclusive = store
            .store_blob(b"exclusive-bytes")
            .expect("exclusive blob");
        let keep_asset = store.create_asset(&keep.id, "Kept").expect("keep asset");
        store
            .create_version(new_version(&keep_asset.id, &keep.id, &shared, 5))
            .expect("keep version");
        let gone_asset = store.create_asset(&gone.id, "Chest").expect("gone asset");
        let v1 = store
            .create_version(new_version(&gone_asset.id, &gone.id, &shared, 5))
            .expect("v1");
        let mut second = new_version(&gone_asset.id, &gone.id, &exclusive, 6);
        second.parent_version_id = Some(v1.id.clone());
        let v2 = store.create_version(second).expect("v2");
        store
            .approve_image_version(&gone.id, &v1.id)
            .expect("approval");

        assert!(store.delete_workspace(&gone.id).expect("delete"));
        assert!(
            !store.delete_workspace(&gone.id).expect("again"),
            "deleting a missing chat reports false"
        );
        assert!(store.get_workspace(&gone.id).expect("get").is_none());
        assert!(store.list_messages(&gone.id).expect("msgs").is_empty());
        assert!(crate::agents::brief::load_brief(&store, &gone.id)
            .expect("brief")
            .is_none());
        assert!(store
            .list_assets_with_versions(&gone.id)
            .expect("assets")
            .is_empty());
        assert!(store.get_version(&v1.id).expect("v1").is_none());
        assert!(store.get_version(&v2.id).expect("v2").is_none());
        // The shared blob stays (the kept chat uses it); the exclusive
        // blob's row and file are gone.
        assert!(store.blob_exists(&shared), "shared blob file kept");
        assert_eq!(store.blob_count().expect("count"), 1);
        assert!(
            !store.blob_exists(&exclusive),
            "exclusive blob file removed"
        );
        // The other chat is untouched.
        assert!(store.get_workspace(&keep.id).expect("keep").is_some());
        assert_eq!(store.list_messages(&keep.id).expect("msgs").len(), 1);
        assert_eq!(
            store.list_assets_with_versions(&keep.id).expect("assets")[0]
                .versions
                .len(),
            1
        );
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }
}
