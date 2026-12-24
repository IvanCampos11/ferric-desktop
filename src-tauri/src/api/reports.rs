//! `POST /reports` (server capability `problem_reports`).

use super::ApiClient;
use crate::{error::Result, problems::Report};

impl ApiClient {
    pub async fn report_problem(&self, report: &Report) -> Result<()> {
        Self::no_content(
            self.authed(self.http.post(self.endpoint(&["reports"])))?
                .json(report),
        )
        .await
    }
}
