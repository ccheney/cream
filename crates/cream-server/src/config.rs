use cream_core::policy::EngineMode;
use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Clone)]
pub struct ServerConfig {
    pub mode: EngineMode,
    pub account_key: String,
    pub bind_addr: SocketAddr,
    pub public_origin: String,
    pub web_dist_dir: PathBuf,
    pub admin_socket_path: PathBuf,
    pub writer_db_url: String,
    pub reader_db_url: String,
    pub allow_local_replay_auth: bool,
    pub operator_email: String,
    pub owner_oidc_subject: Option<String>,
    pub oidc_issuer: String,
    pub google_client_id: Option<String>,
    pub google_client_secret: Option<String>,
    pub google_redirect_uri: String,
    /// Publishable LogoKit token (`pk_*` only, never secret `sk_*`) delivered solely to authenticated owners.
    pub logokit_publishable_key: Option<String>,
    pub session_ttl_seconds: i64,
}

impl std::fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerConfig")
            .field("mode", &self.mode)
            .field("account_key", &self.account_key)
            .field("bind_addr", &self.bind_addr)
            .field("public_origin", &self.public_origin)
            .field("web_dist_dir", &self.web_dist_dir)
            .field("admin_socket_path", &self.admin_socket_path)
            .field("allow_local_replay_auth", &self.allow_local_replay_auth)
            .field("operator_email", &self.operator_email)
            .field("google_oidc_enabled", &self.google_oidc_enabled())
            .finish()
    }
}

impl ServerConfig {
    pub fn from_env(mode: EngineMode) -> Self {
        let bind_addr: SocketAddr = env::var("CREAM_BIND_ADDR")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 3001)));
        let public_origin = env::var("CREAM_PUBLIC_ORIGIN")
            .unwrap_or_else(|_| format!("http://localhost:{}", bind_addr.port()));
        let web_dist_dir = PathBuf::from(
            env::var("CREAM_WEB_DIST_DIR").unwrap_or_else(|_| "web/dist".to_string()),
        );
        let admin_socket_path = PathBuf::from(
            env::var("CREAM_ADMIN_SOCKET").unwrap_or_else(|_| "/tmp/cream-admin.sock".to_string()),
        );
        let writer_db_url = env::var("CREAM_WRITER_DB_URL")
            .or_else(|_| env::var("DATABASE_URL"))
            .unwrap_or_else(|_| "postgres://cream:cream_local@127.0.0.1:5432/cream".to_string());
        let reader_db_url = env::var("CREAM_READER_DB_URL").unwrap_or_else(|_| {
            "postgres://cream_reader:cream_reader_local@127.0.0.1:5432/cream".to_string()
        });

        let cream_env = env::var("CREAM_ENV").unwrap_or_else(|_| "local".to_string());
        let allow_local_replay_auth = env::var("CREAM_ALLOW_LOCAL_REPLAY_AUTH")
            .map(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "yes"))
            .unwrap_or_else(|_| mode == EngineMode::Replay || cream_env.eq_ignore_ascii_case("local"));

        let operator_email = env::var("OPERATOR_EMAIL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "owner@cream.local".to_string());
        let owner_oidc_subject = env::var("OWNER_OIDC_SUBJECT")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let oidc_issuer = env::var("OIDC_ISSUER")
            .unwrap_or_else(|_| "https://accounts.google.com".to_string());

        let google_client_id = env::var("GOOGLE_CLIENT_ID")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let google_client_secret = env::var("GOOGLE_CLIENT_SECRET")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let google_redirect_uri = env::var("GOOGLE_REDIRECT_URI")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                format!(
                    "{}/api/auth/callback/google",
                    public_origin.trim_end_matches('/')
                )
            });
        let logokit_publishable_key = env::var("LOGOKIT_API_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| s.starts_with("pk_"));

        Self {
            mode,
            account_key: env::var("CREAM_ACCOUNT_KEY").unwrap_or_else(|_| "paper-primary".to_string()),
            bind_addr,
            public_origin,
            web_dist_dir,
            admin_socket_path,
            writer_db_url,
            reader_db_url,
            allow_local_replay_auth,
            operator_email,
            owner_oidc_subject,
            oidc_issuer,
            google_client_id,
            google_client_secret,
            google_redirect_uri,
            logokit_publishable_key,
            session_ttl_seconds: 28_800,
        }
    }

    pub fn google_oidc_enabled(&self) -> bool {
        self.google_client_id.is_some() && self.google_client_secret.is_some()
    }

    pub fn is_https(&self) -> bool {
        self.public_origin.starts_with("https://")
    }
}
