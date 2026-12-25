//! Builds the top-level server router.

use super::cursor::CursorApiState;

pub fn router(state: CursorApiState) -> axum::Router {
    super::cursor::router(state)
}
