//! Nuitee (LiteAPI) flight search. A stub until the client is written.

use crate::tools::duffel::{Flight, FlightQuery};

#[derive(Debug, thiserror::Error)]
pub enum NuiteeError {
    #[error("nuitee request failed: {0}")]
    Http(#[from] reqwest::Error),
}

#[derive(Clone)]
pub struct NuiteeClient {
    #[allow(dead_code)]
    http: reqwest::Client,
    #[allow(dead_code)]
    api_key: String,
    #[allow(dead_code)]
    base_url: String,
}

impl NuiteeClient {
    pub fn new(http: reqwest::Client, api_key: String, base_url: String) -> Self {
        Self { http, api_key, base_url }
    }

    pub async fn search(&self, _query: &FlightQuery) -> Result<Vec<Flight>, NuiteeError> {
        Ok(Vec::new())
    }
}
