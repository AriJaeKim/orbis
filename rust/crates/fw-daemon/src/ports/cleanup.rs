use std::time::Instant;
thread_local! {pub(crate) static END: std::cell::Cell<Option<Instant>> = const {std::cell::Cell::new(None)};}
pub(crate) fn running() -> bool {
    END.get().is_some()
}
pub(crate) struct Budget;
impl Drop for Budget {
    fn drop(&mut self) {
        END.set(None)
    }
}
