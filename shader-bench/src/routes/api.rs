use aide::axum::ApiRouter;

use super::{bench, config, healthz, hello, whoami};
use crate::prelude::*;

pub fn router(state: AppState) -> ApiRouter<AppState> {
    ApiRouter::<AppState>::new()
        .nest("/bench", bench::router())
        .nest("/config", config::router())
        .nest("/healthz", healthz::router())
        .nest("/hello", hello::router(state))
        .nest("/whoami", whoami::router())
}
