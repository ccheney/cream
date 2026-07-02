use std::{net::SocketAddr, time::Duration};

use thiserror::Error;

const DEFAULT_HOST: &str = "127.0.0.1";
const DEFAULT_PORT: u16 = 3011;
const DEFAULT_STREAM_PROXY_URL: &str = "http://localhost:50052";
const DEFAULT_ALERT_BUFFER_SIZE: usize = 100;
const DEFAULT_STATUS_POLL_MS: u64 = 15_000;

#[derive(Clone, Debug)]
pub struct Config {
    pub bind_addr: SocketAddr,
    pub stream_proxy_url: String,
    pub alert_buffer_size: usize,
    pub status_poll_interval: Duration,
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("invalid {name}: {value}")]
    InvalidValue { name: &'static str, value: String },
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        let host = std::env::var("API_HOST").unwrap_or_else(|_| DEFAULT_HOST.to_string());
        let port = parse_env_u16("PORT", DEFAULT_PORT)?;
        let bind_addr = format!("{host}:{port}")
            .parse::<SocketAddr>()
            .map_err(|_| ConfigError::InvalidValue {
                name: "API_HOST/PORT",
                value: format!("{host}:{port}"),
            })?;

        let stream_proxy_url = std::env::var("STREAM_PROXY_URL")
            .unwrap_or_else(|_| DEFAULT_STREAM_PROXY_URL.to_string());
        let alert_buffer_size =
            parse_env_usize("SCANNER_ALERT_BUFFER_SIZE", DEFAULT_ALERT_BUFFER_SIZE)?;
        let status_poll_ms = parse_env_u64("SCANNER_STATUS_POLL_MS", DEFAULT_STATUS_POLL_MS)?;

        Ok(Self {
            bind_addr,
            stream_proxy_url,
            alert_buffer_size,
            status_poll_interval: Duration::from_millis(status_poll_ms),
        })
    }
}

fn parse_env_u16(name: &'static str, default: u16) -> Result<u16, ConfigError> {
    match std::env::var(name) {
        Ok(value) => value
            .parse::<u16>()
            .map_err(|_| ConfigError::InvalidValue { name, value }),
        Err(_) => Ok(default),
    }
}

fn parse_env_u64(name: &'static str, default: u64) -> Result<u64, ConfigError> {
    match std::env::var(name) {
        Ok(value) => value
            .parse::<u64>()
            .map_err(|_| ConfigError::InvalidValue { name, value }),
        Err(_) => Ok(default),
    }
}

fn parse_env_usize(name: &'static str, default: usize) -> Result<usize, ConfigError> {
    match std::env::var(name) {
        Ok(value) => value
            .parse::<usize>()
            .map_err(|_| ConfigError::InvalidValue { name, value }),
        Err(_) => Ok(default),
    }
}
