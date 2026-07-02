#[allow(
    missing_docs,
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::unwrap_used,
    clippy::expect_used
)]
pub mod cream {
    pub mod v1 {
        tonic::include_proto!("cream.v1");
    }
}
