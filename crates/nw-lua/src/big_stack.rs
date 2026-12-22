//! Room for the recursion that trees of code need.

use crate::LuaError;

/// Enough for every pass over a tree as deep as lowering allows, unoptimized too. The
/// system only sets aside the part that gets used.
const SIZE: usize = 512 * 1024 * 1024;

/// Run `work` on a thread with a stack large enough for any code that lowering accepts.
///
/// # Errors
///
/// Returns the error of `work`, or [`LuaError::Emit`] when the thread cannot start.
pub(crate) fn run<T: Send>(
    work: impl FnOnce() -> Result<T, LuaError> + Send,
) -> Result<T, LuaError> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("nw-lua".to_string())
            .stack_size(SIZE)
            .spawn_scoped(scope, work)
            .map_err(|error| LuaError::Emit(format!("failed to start a worker: {error}")))?
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}
