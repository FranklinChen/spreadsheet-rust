#![warn(missing_docs)]
//! A reactive spreadsheet implementation using a monadic dataflow model.
//!
//! This implementation is based on the architecture described in
//! ["How to implement a spreadsheet"](https://semantic-domain.blogspot.com/2015/07/how-to-implement-spreadsheet.html).
//!
//! The core idea is that cells are mutable containers holding expressions that can depend on other cells.
//! Changes automatically propagate through the dependency graph via bidirectional tracking.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fmt;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicUsize, Ordering};

// ============================================================================
// Global ID counter for cell identification
// ============================================================================

/// Global counter for generating unique cell IDs.
/// Uses AtomicUsize for thread safety (though this implementation is single-threaded).
static CELL_ID_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Generate a new unique cell ID.
fn new_cell_id() -> usize {
    CELL_ID_COUNTER.fetch_add(1, Ordering::SeqCst)
}

// ============================================================================
// Thread-local state for cycle detection and invalidation deduplication
// ============================================================================

thread_local! {
    /// Set of cell IDs currently being evaluated, for cycle detection.
    static EVALUATING: RefCell<HashSet<usize>> = RefCell::new(HashSet::new());

    /// Set of cell IDs already invalidated in the current cascade, for deduplication.
    static INVALIDATING: RefCell<HashSet<usize>> = RefCell::new(HashSet::new());

    /// Queue of cells to invalidate when the outermost `batch` completes.
    /// `None` means not inside a batch; `Some(vec)` means batching.
    static BATCH_QUEUE: RefCell<Option<Vec<ECell>>> = const { RefCell::new(None) };
}

/// RAII guard that tracks a cell as "being evaluated" for cycle detection.
/// Automatically removes the cell from the evaluating set on drop.
struct EvalGuard(usize);

impl EvalGuard {
    /// Enter evaluation for the given cell ID. Panics if already evaluating (cycle).
    fn enter(id: usize) -> Self {
        EVALUATING.with(|set| {
            if !set.borrow_mut().insert(id) {
                panic!("Cycle detected: cell {id} is already being evaluated");
            }
        });
        EvalGuard(id)
    }
}

impl Drop for EvalGuard {
    fn drop(&mut self) {
        EVALUATING.with(|set| {
            set.borrow_mut().remove(&self.0);
        });
    }
}

// ============================================================================
// CycleError
// ============================================================================

/// Error returned by [`try_run`] when a dependency cycle is detected during evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CycleError;

impl fmt::Display for CycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("dependency cycle detected during evaluation")
    }
}

impl std::error::Error for CycleError {}

// ============================================================================
// Type Erasure: ECell and WeakECell
// ============================================================================

/// A type-erased cell that can hold any `Cell<T>`.
/// This allows heterogeneous collections of cells with different types,
/// which is essential for dependency tracking across different cell types.
pub trait CellTrait {
    /// Get the unique ID of this cell.
    fn id(&self) -> usize;

    /// Invalidate this cell, clearing its cached value and propagating to observers.
    fn invalidate(&self);

    /// Add an observer to this cell's observer list.
    fn add_observer(&self, observer: WeakECell);

    /// Remove an observer from this cell's observer list.
    fn remove_observer(&self, observer_id: usize);
}

/// A type-erased strong reference to a cell.
/// This is used in the `reads` list (cells we depend on).
#[derive(Clone)]
pub struct ECell(Rc<dyn CellTrait>);

impl ECell {
    /// Get the ID of the wrapped cell.
    pub fn id(&self) -> usize {
        self.0.id()
    }

    /// Create a weak reference to this cell.
    pub fn downgrade(&self) -> WeakECell {
        WeakECell(Rc::downgrade(&self.0))
    }
}

impl fmt::Debug for ECell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ECell").field(&self.id()).finish()
    }
}

/// A type-erased weak reference to a cell.
/// This is used in the `observers` list to prevent reference cycles.
///
/// Memory management: Using Weak references here is crucial to break the cycle:
/// - Cell A reads Cell B: A.reads contains strong Rc to B
/// - Cell B is observed by A: B.observers contains weak reference to A
///
/// This allows automatic cleanup when no strong references remain.
#[derive(Clone)]
pub struct WeakECell(Weak<dyn CellTrait>);

impl WeakECell {
    /// Try to upgrade this weak reference to a strong reference.
    /// Returns None if the cell has been dropped.
    pub fn upgrade(&self) -> Option<ECell> {
        self.0.upgrade().map(ECell)
    }

    /// Get the ID of the wrapped cell, if it still exists.
    pub fn id(&self) -> Option<usize> {
        self.upgrade().map(|e| e.id())
    }
}

impl fmt::Debug for WeakECell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("WeakECell").field(&self.id()).finish()
    }
}

// ============================================================================
// Expression Type and Monad Operations
// ============================================================================

/// An expression that computes a value of type T and tracks dependencies.
///
/// An expression is a computation that:
/// - Returns a value of type T
/// - Returns a list of cells that were read during the computation (dependencies)
///
/// The expression is implemented as a boxed closure for maximum flexibility.
/// Uses Fn (not FnOnce) because cells need to re-evaluate expressions after invalidation.
pub struct Exp<T> {
    computation: Rc<dyn Fn() -> (T, Vec<ECell>)>,
}

impl<T> Exp<T> {
    /// Create a new expression from a closure.
    fn new<F>(f: F) -> Self
    where
        F: Fn() -> (T, Vec<ECell>) + 'static,
    {
        Exp {
            computation: Rc::new(f),
        }
    }

    /// Run the expression and return the value and dependencies.
    fn run_inner(&self) -> (T, Vec<ECell>) {
        (self.computation)()
    }
}

impl<T> Clone for Exp<T> {
    fn clone(&self) -> Self {
        Exp {
            computation: Rc::clone(&self.computation),
        }
    }
}

impl<T> fmt::Debug for Exp<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Exp<..>")
    }
}

/// Create a pure expression that returns a value with no dependencies.
/// This is the monadic `return` operation.
///
/// Rust difference from OCaml: Requires T: Clone because Fn closures can be called
/// multiple times, so the value must be cloneable.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let exp = return_(42);
/// assert_eq!(run(&exp), 42);
/// ```
pub fn return_<T: Clone + 'static>(value: T) -> Exp<T> {
    Exp::new(move || (value.clone(), vec![]))
}

/// Merge two dependency lists, removing duplicates based on cell ID.
/// This is used when sequencing expressions with bind.
fn union(mut xs: Vec<ECell>, ys: Vec<ECell>) -> Vec<ECell> {
    for y in ys {
        let y_id = y.id();
        if !xs.iter().any(|x| x.id() == y_id) {
            xs.push(y);
        }
    }
    xs
}

/// Bind operation for sequencing expressions.
/// This is the monadic `>>=` operation.
///
/// `bind(exp, f)` runs `exp` to get value `a`, then runs `f(a)` to get the final result.
/// Dependencies from both expressions are merged.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let exp = bind(return_(3), |x| return_(x * 2));
/// assert_eq!(run(&exp), 6);
/// ```
pub fn bind<T: 'static, U: 'static, F>(exp: Exp<T>, f: F) -> Exp<U>
where
    F: Fn(T) -> Exp<U> + 'static,
{
    let f = Rc::new(f);
    Exp::new(move || {
        let (a, deps1) = exp.run_inner();
        let (b, deps2) = f(a).run_inner();
        (b, union(deps1, deps2))
    })
}

/// Run an expression and return only the value, discarding dependencies.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// assert_eq!(run(&return_(7)), 7);
/// ```
pub fn run<T>(exp: &Exp<T>) -> T {
    exp.run_inner().0
}

/// Run an expression, returning `Err(CycleError)` if a dependency cycle is detected.
///
/// This is the non-panicking alternative to [`run`]. It uses `catch_unwind` internally
/// to catch the cycle-detection panic from [`get`]. Non-cycle panics are re-raised.
///
/// The `EvalGuard` RAII guard ensures proper cleanup during unwinding.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let a = cell_with(1);
/// assert_eq!(try_run(&get(a)), Ok(1));
/// ```
///
/// ```
/// use spreadsheet::*;
///
/// let a = cell_with(1);
/// set(a.clone(), bind(get(a.clone()), |v| return_(v + 1)));
/// assert!(try_run(&get(a)).is_err());
/// ```
pub fn try_run<T>(exp: &Exp<T>) -> Result<T, CycleError> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(exp))) {
        Ok(value) => Ok(value),
        Err(payload) => {
            let is_cycle = payload
                .downcast_ref::<String>()
                .is_some_and(|s| s.starts_with("Cycle detected"));
            if is_cycle {
                Err(CycleError)
            } else {
                std::panic::resume_unwind(payload)
            }
        }
    }
}

/// Apply a function to the result of an expression.
///
/// `map(exp, f)` is equivalent to `bind(exp, |a| return_(f(a)))`.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let exp = map(return_(5), |x| x * 3);
/// assert_eq!(run(&exp), 15);
/// ```
pub fn map<T: 'static, U: Clone + 'static, F>(exp: Exp<T>, f: F) -> Exp<U>
where
    F: Fn(T) -> U + 'static,
{
    bind(exp, move |a| return_(f(a)))
}

// ============================================================================
// Cell Implementation
// ============================================================================

/// The internal state of a cell.
/// This is wrapped in Rc<RefCell<...>> for shared ownership and interior mutability.
struct CellInner<T> {
    /// The expression that defines this cell's value.
    code: Exp<T>,

    /// The cached value (Some if evaluated, None if needs recomputation).
    value: Option<T>,

    /// Cells that this cell depends on (strong references).
    reads: Vec<ECell>,

    /// Cells that depend on this cell (weak references to prevent cycles).
    observers: Vec<WeakECell>,

    /// Unique identifier for this cell.
    id: usize,

    /// Callbacks invoked on re-evaluation (cache miss in `get()`).
    #[allow(clippy::type_complexity)]
    watchers: Vec<(usize, Rc<dyn Fn(&T)>)>,
}

/// A cell is a mutable container that holds a value of type T.
/// Cells can depend on other cells and automatically update when dependencies change.
///
/// Memory management: Cells use Rc<RefCell<...>> for shared ownership and interior mutability.
/// The RefCell allows mutation even when the Rc is shared.
pub struct Cell<T> {
    inner: Rc<RefCell<CellInner<T>>>,
}

impl<T> Clone for Cell<T> {
    fn clone(&self) -> Self {
        Cell {
            inner: Rc::clone(&self.inner),
        }
    }
}

impl<T: Clone + 'static> Cell<T> {
    /// Get the unique ID of this cell.
    pub fn id(&self) -> usize {
        self.inner.borrow().id
    }

    /// Convert this cell to a type-erased ECell.
    pub fn to_ecell(&self) -> ECell {
        ECell(Rc::clone(&self.inner) as Rc<dyn CellTrait>)
    }

    /// Check whether this cell has a cached value.
    pub fn has_value(&self) -> bool {
        self.inner.borrow().value.is_some()
    }

    /// Return the IDs of cells this cell depends on.
    pub fn reads_ids(&self) -> Vec<usize> {
        self.inner.borrow().reads.iter().map(|r| r.id()).collect()
    }

    /// Return the IDs of cells that depend on this cell.
    pub fn observer_ids(&self) -> Vec<usize> {
        self.inner
            .borrow()
            .observers
            .iter()
            .filter_map(|o| o.id())
            .collect()
    }
}

impl<T: Clone + fmt::Debug + 'static> fmt::Debug for Cell<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.inner.borrow();
        f.debug_struct("Cell")
            .field("id", &inner.id)
            .field("has_value", &inner.value.is_some())
            .field("reads_count", &inner.reads.len())
            .field("observers_count", &inner.observers.len())
            .finish()
    }
}

/// Display the cached value, or `<unevaluated>` if not yet computed.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let c = cell_with(42);
/// let _ = run(&get(c.clone()));
/// assert_eq!(format!("{c}"), "42");
/// ```
impl<T: Clone + fmt::Display + 'static> fmt::Display for Cell<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.inner.borrow().value {
            Some(v) => write!(f, "{v}"),
            None => f.write_str("<unevaluated>"),
        }
    }
}

impl<T: Clone + 'static> CellTrait for RefCell<CellInner<T>> {
    fn id(&self) -> usize {
        self.borrow().id
    }

    fn invalidate(&self) {
        let self_id = self.borrow().id;

        // Deduplication: skip if already invalidated in this cascade
        let already_invalidated = INVALIDATING.with(|set| !set.borrow_mut().insert(self_id));
        if already_invalidated {
            return;
        }

        let mut inner = self.borrow_mut();

        // Get the lists before clearing them (we need to iterate)
        let observers = std::mem::take(&mut inner.observers);
        let reads = std::mem::take(&mut inner.reads);

        // Clear the cached value
        inner.value = None;

        // Drop the borrow before recursing
        drop(inner);

        // Remove ourselves from each dependency's observer list
        for read_cell in reads {
            read_cell.0.remove_observer(self_id);
        }

        // Recursively invalidate all observers
        for observer in observers {
            if let Some(obs_cell) = observer.upgrade() {
                obs_cell.0.invalidate();
            }
            // If upgrade fails, the observer was already dropped, nothing to do
        }
    }

    fn add_observer(&self, observer: WeakECell) {
        self.borrow_mut().observers.push(observer);
    }

    fn remove_observer(&self, observer_id: usize) {
        self.borrow_mut()
            .observers
            .retain(|obs| obs.id() != Some(observer_id));
    }
}

// ============================================================================
// Public API Functions
// ============================================================================

/// Create a new cell with the given expression.
///
/// This is the monadic `cell` operation that returns an expression
/// producing a new `Cell<T>`.
///
/// Rust difference from OCaml: We clone the expression when creating the cell.
/// This is necessary because Fn closures can be called multiple times.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let c = run(&cell(return_(10)));
/// assert_eq!(run(&get(c)), 10);
/// ```
pub fn cell<T: Clone + 'static>(exp: Exp<T>) -> Exp<Cell<T>> {
    Exp::new(move || {
        let cell = Cell {
            inner: Rc::new(RefCell::new(CellInner {
                code: exp.clone(),
                value: None,
                reads: vec![],
                observers: vec![],
                id: new_cell_id(),
                watchers: vec![],
            })),
        };
        (cell, vec![])
    })
}

/// Create a cell initialized with a constant value.
///
/// This is a convenience function equivalent to `run(&cell(return_(value)))`.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let c = cell_with(42);
/// assert_eq!(run(&get(c)), 42);
/// ```
pub fn cell_with<T: Clone + 'static>(value: T) -> Cell<T> {
    run(&cell(return_(value)))
}

/// Create a new cell from an expression, evaluating immediately.
///
/// This is a convenience for `run(&cell(exp))`.
///
/// **Extension:** This is a convenience not in the original model.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let a = cell_with(3);
/// let b = cell_from(map(get(a.clone()), |v| v * 2));
/// assert_eq!(run(&get(b)), 6);
/// ```
pub fn cell_from<T: Clone + 'static>(exp: Exp<T>) -> Cell<T> {
    run(&cell(exp))
}

/// Get the value of a cell, evaluating it if necessary.
///
/// This operation:
/// 1. Returns the cached value if available
/// 2. Otherwise, evaluates the cell's expression
/// 3. Caches the result
/// 4. Registers this cell as an observer of its dependencies
/// 5. Returns the value along with this cell in the dependency list
///
/// Panics if a dependency cycle is detected (a cell transitively depends on itself).
/// Use [`try_run`] for a non-panicking alternative.
///
/// Rust difference from OCaml: We must carefully manage RefCell borrows to avoid panics.
/// We clone the code expression before dropping the borrow, then re-acquire the borrow later.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let c = cell_with(5);
/// assert_eq!(run(&get(c)), 5);
/// ```
pub fn get<T: Clone + 'static>(cell: Cell<T>) -> Exp<T> {
    Exp::new(move || {
        let ecell = cell.to_ecell();
        let inner = cell.inner.borrow();

        // Check if we have a cached value
        if let Some(ref value) = inner.value {
            let result = value.clone();
            drop(inner); // Release borrow
            return (result, vec![ecell]);
        }

        // No cached value, need to evaluate
        // Clone the code so we can run it without holding the borrow
        let code = inner.code.clone();
        let cell_id = inner.id;
        drop(inner); // Must drop before evaluating (evaluation might access other cells)

        // Cycle detection: panics if this cell is already being evaluated
        let _guard = EvalGuard::enter(cell_id);

        // Evaluate the expression
        let (value, deps) = code.run_inner();

        // Register ourselves as an observer of our dependencies (before moving deps)
        let weak_self = ecell.downgrade();
        for dep in &deps {
            dep.0.add_observer(weak_self.clone());
        }

        // Cache the value and move deps into reads (no clone needed)
        let mut inner = cell.inner.borrow_mut();
        inner.value = Some(value.clone());
        inner.reads = deps; // move, not clone
        let watchers = inner.watchers.clone();
        drop(inner); // Drop before firing watchers

        // Fire watchers on re-evaluation (cache miss)
        for (_, watcher) in &watchers {
            watcher(&value);
        }

        (value, vec![ecell])
    })
}

/// Set a cell's expression to a new value and invalidate all dependents.
///
/// This operation:
/// 1. Updates the cell's code to the new expression
/// 2. Invalidates the cell, triggering the cascade to all observers
///
/// Diamond dependency patterns are handled efficiently: each cell is
/// invalidated at most once per `set` call.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let c = cell_with(1);
/// set(c.clone(), return_(2));
/// assert_eq!(run(&get(c)), 2);
/// ```
pub fn set<T: Clone + 'static>(cell: Cell<T>, exp: Exp<T>) {
    cell.inner.borrow_mut().code = exp;
    let batching = BATCH_QUEUE.with(|q| {
        let mut q = q.borrow_mut();
        if let Some(ref mut queue) = *q {
            queue.push(cell.to_ecell());
            true
        } else {
            false
        }
    });
    if !batching {
        INVALIDATING.with(|set| set.borrow_mut().clear());
        cell.inner.invalidate();
        INVALIDATING.with(|set| set.borrow_mut().clear());
    }
}

/// Register a callback invoked each time the cell re-evaluates.
///
/// Fires lazily on [`get`] cache misses (after invalidation), not on [`set`].
/// Watchers do not fire when the cached value is returned.
///
/// Returns a [`WatchHandle`] that can be used to remove the watcher via
/// [`WatchHandle::unwatch`]. Dropping the handle without calling `unwatch`
/// preserves the watcher (no auto-removal on drop).
///
/// **Extension:** Side-effectful observation extends beyond the original
/// purely functional model.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
/// use std::cell::Cell as StdCell;
///
/// let a = cell_with(1);
/// let count = std::rc::Rc::new(StdCell::new(0));
/// let count2 = count.clone();
/// watch(&a, move |_v| { count2.set(count2.get() + 1); });
///
/// // First get evaluates (fires watcher)
/// assert_eq!(run(&get(a.clone())), 1);
/// assert_eq!(count.get(), 1);
///
/// // Cached get does not fire watcher
/// assert_eq!(run(&get(a.clone())), 1);
/// assert_eq!(count.get(), 1);
///
/// // After set + get, watcher fires again
/// set(a.clone(), return_(2));
/// assert_eq!(run(&get(a.clone())), 2);
/// assert_eq!(count.get(), 2);
/// ```
pub fn watch<T: Clone + 'static, F: Fn(&T) + 'static>(cell: &Cell<T>, f: F) -> WatchHandle<T> {
    let id = new_cell_id();
    cell.inner.borrow_mut().watchers.push((id, Rc::new(f)));
    WatchHandle {
        cell: cell.clone(),
        id,
    }
}

/// Handle returned by [`watch`] that can remove the watcher.
///
/// Call [`unwatch`](WatchHandle::unwatch) to remove the callback.
/// Dropping the handle without calling `unwatch` preserves the watcher.
pub struct WatchHandle<T: Clone + 'static> {
    cell: Cell<T>,
    id: usize,
}

impl<T: Clone + 'static> WatchHandle<T> {
    /// Remove the watcher from the cell. Idempotent: calling multiple times is safe.
    pub fn unwatch(&self) {
        self.cell
            .inner
            .borrow_mut()
            .watchers
            .retain(|(wid, _)| *wid != self.id);
    }
}

/// Read the cached value of a cell without evaluating or creating a dependency.
///
/// Returns `None` if the cell has not been evaluated or has been invalidated.
///
/// **Extension:** Passive observation is not part of the original model.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let a = cell_with(1);
/// assert_eq!(peek(&a), None); // not yet evaluated
///
/// let _ = run(&get(a.clone()));
/// assert_eq!(peek(&a), Some(1));
///
/// set(a.clone(), return_(2));
/// assert_eq!(peek(&a), None); // invalidated
///
/// let _ = run(&get(a.clone()));
/// assert_eq!(peek(&a), Some(2));
/// ```
pub fn peek<T: Clone + 'static>(cell: &Cell<T>) -> Option<T> {
    cell.inner.borrow().value.clone()
}

/// Defer invalidation from [`set`] calls until the outermost `batch` returns.
///
/// Inside a `batch`, calls to [`set`] update the cell's code but do not
/// immediately invalidate dependents. When the outermost `batch` returns,
/// all queued cells are invalidated with deduplication.
///
/// Nested `batch` calls are transparent — sets accumulate in the same queue,
/// and only the outermost batch flushes.
///
/// **Extension:** Batched updates are not part of the original model.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let a = cell_with(1);
/// let b = cell_with(2);
/// let c = run(&cell(map2(a.clone(), b.clone(), |x, y| x + y)));
/// let _ = run(&get(c.clone()));
///
/// batch(|| {
///     set(a.clone(), return_(10));
///     set(b.clone(), return_(20));
/// });
/// assert_eq!(run(&get(c)), 30);
/// ```
pub fn batch<R>(f: impl FnOnce() -> R) -> R {
    let was_batching = BATCH_QUEUE.with(|q| q.borrow().is_some());
    if !was_batching {
        BATCH_QUEUE.with(|q| *q.borrow_mut() = Some(Vec::new()));
    }

    struct FlushGuard(bool);
    impl Drop for FlushGuard {
        fn drop(&mut self) {
            if self.0 {
                let queue = BATCH_QUEUE.with(|q| q.borrow_mut().take().unwrap_or_default());
                INVALIDATING.with(|set| set.borrow_mut().clear());
                for ecell in queue {
                    ecell.0.invalidate();
                }
                INVALIDATING.with(|set| set.borrow_mut().clear());
            }
        }
    }

    let _guard = FlushGuard(!was_batching);
    f()
}

/// Read one or more cells and apply a function to their values.
///
/// Generates the nested `bind`/`get`/`map` chain automatically with all
/// necessary cloning. Cell arguments must be identifiers.
///
/// **Extension:** Macro convenience not in the original model.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let a = cell_with(3);
/// let b = cell_with(4);
/// let result = run(&map_cells!(a, b, |x, y| x + y));
/// assert_eq!(result, 7);
/// ```
#[macro_export]
macro_rules! map_cells {
    // Single cell: just map
    ($c:ident, |$v:ident| $body:expr) => {{
        let $c = ::std::clone::Clone::clone(&$c);
        $crate::map($crate::get($c), move |$v| $body)
    }};

    // Entry 2+ cells: auto-clone, wrap f in Rc, delegate to @step
    ($c:ident, $($rest_c:ident),+, |$v:ident, $($rest_v:ident),+| $body:expr) => {{
        let $c = ::std::clone::Clone::clone(&$c);
        $(let $rest_c = ::std::clone::Clone::clone(&$rest_c);)+
        let __mc_f = ::std::rc::Rc::new(move |$v, $($rest_v),+| $body);
        $crate::map_cells!(@step __mc_f; $c, $($rest_c),+; $v, $($rest_v),+;)
    }};

    // Last cell: map, apply f to all accumulated + final values
    (@step $f:ident; $c:ident; $v:ident; $($prev_v:ident),+) => {{
        let $c = ::std::clone::Clone::clone(&$c);
        let $f = ::std::rc::Rc::clone(&$f);
        $(let $prev_v = ::std::clone::Clone::clone(&$prev_v);)+
        $crate::map($crate::get($c), move |$v| $f($($prev_v.clone(),)+ $v))
    }};

    // Recursive: bind current cell, clone remaining into closure
    (@step $f:ident; $c:ident, $($rest_c:ident),+; $v:ident, $($rest_v:ident),+; $($prev_v:ident),*) => {{
        let $c = ::std::clone::Clone::clone(&$c);
        $(let $rest_c = ::std::clone::Clone::clone(&$rest_c);)+
        let $f = ::std::rc::Rc::clone(&$f);
        $(let $prev_v = ::std::clone::Clone::clone(&$prev_v);)*
        $crate::bind($crate::get($c), move |$v| {
            $crate::map_cells!(@step $f; $($rest_c),+; $($rest_v),+; $($prev_v,)* $v)
        })
    }};
}

/// Read two cells and return their values as a tuple.
///
/// This is more ergonomic than nested `bind`/`get` calls.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let a = cell_with(3);
/// let b = cell_with(4);
/// assert_eq!(run(&get2(a, b)), (3, 4));
/// ```
pub fn get2<T: Clone + 'static, U: Clone + 'static>(a: Cell<T>, b: Cell<U>) -> Exp<(T, U)> {
    bind(get(a), move |av| {
        let b = b.clone();
        map(get(b), move |bv| (av.clone(), bv))
    })
}

/// Read three cells and return their values as a tuple.
///
/// This is more ergonomic than nested `bind`/`get` calls.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let a = cell_with(1);
/// let b = cell_with(2);
/// let c = cell_with(3);
/// assert_eq!(run(&get3(a, b, c)), (1, 2, 3));
/// ```
pub fn get3<T: Clone + 'static, U: Clone + 'static, V: Clone + 'static>(
    a: Cell<T>,
    b: Cell<U>,
    c: Cell<V>,
) -> Exp<(T, U, V)> {
    bind(get(a), move |av| {
        let b = b.clone();
        let c = c.clone();
        bind(get(b), move |bv| {
            let av = av.clone();
            let c = c.clone();
            map(get(c), move |cv| (av.clone(), bv.clone(), cv))
        })
    })
}

/// Read two cells and apply a function to their values.
///
/// `map2(a, b, f)` is equivalent to `bind(get(a), |av| map(get(b), |bv| f(av, bv)))`.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let a = cell_with(3);
/// let b = cell_with(4);
/// assert_eq!(run(&map2(a, b, |x, y| x + y)), 7);
/// ```
pub fn map2<T: Clone + 'static, U: Clone + 'static, V: Clone + 'static, F>(
    a: Cell<T>,
    b: Cell<U>,
    f: F,
) -> Exp<V>
where
    F: Fn(T, U) -> V + 'static,
{
    let f = Rc::new(f);
    bind(get(a), move |av| {
        let f = f.clone();
        let b = b.clone();
        map(get(b), move |bv| f(av.clone(), bv))
    })
}

/// Read three cells and apply a function to their values.
///
/// `map3(a, b, c, f)` is equivalent to nested `bind`/`get`/`map` calls over all three cells.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let a = cell_with(1);
/// let b = cell_with(2);
/// let c = cell_with(3);
/// assert_eq!(run(&map3(a, b, c, |x, y, z| x + y + z)), 6);
/// ```
pub fn map3<T: Clone + 'static, U: Clone + 'static, V: Clone + 'static, W: Clone + 'static, F>(
    a: Cell<T>,
    b: Cell<U>,
    c: Cell<V>,
    f: F,
) -> Exp<W>
where
    F: Fn(T, U, V) -> W + 'static,
{
    let f = Rc::new(f);
    bind(get(a), move |av| {
        let f = f.clone();
        let b = b.clone();
        let c = c.clone();
        bind(get(b), move |bv| {
            let f = f.clone();
            let av = av.clone();
            let c = c.clone();
            map(get(c), move |cv| f(av.clone(), bv.clone(), cv))
        })
    })
}

/// Read four cells and return their values as a tuple.
///
/// **Extension:** Multi-cell convenience not in the original model.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let a = cell_with(1);
/// let b = cell_with(2);
/// let c = cell_with(3);
/// let d = cell_with(4);
/// assert_eq!(run(&get4(a, b, c, d)), (1, 2, 3, 4));
/// ```
pub fn get4<T: Clone + 'static, U: Clone + 'static, V: Clone + 'static, W: Clone + 'static>(
    a: Cell<T>,
    b: Cell<U>,
    c: Cell<V>,
    d: Cell<W>,
) -> Exp<(T, U, V, W)> {
    bind(get(a), move |av| {
        let b = b.clone();
        let c = c.clone();
        let d = d.clone();
        bind(get(b), move |bv| {
            let av = av.clone();
            let c = c.clone();
            let d = d.clone();
            bind(get(c), move |cv| {
                let av = av.clone();
                let bv = bv.clone();
                let d = d.clone();
                map(get(d), move |dv| (av.clone(), bv.clone(), cv.clone(), dv))
            })
        })
    })
}

/// Read four cells and apply a function to their values.
///
/// **Extension:** Multi-cell convenience not in the original model.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let a = cell_with(1);
/// let b = cell_with(2);
/// let c = cell_with(3);
/// let d = cell_with(4);
/// assert_eq!(run(&map4(a, b, c, d, |w, x, y, z| w + x + y + z)), 10);
/// ```
pub fn map4<
    T: Clone + 'static,
    U: Clone + 'static,
    V: Clone + 'static,
    W: Clone + 'static,
    X: Clone + 'static,
    F,
>(
    a: Cell<T>,
    b: Cell<U>,
    c: Cell<V>,
    d: Cell<W>,
    f: F,
) -> Exp<X>
where
    F: Fn(T, U, V, W) -> X + 'static,
{
    let f = Rc::new(f);
    bind(get(a), move |av| {
        let f = f.clone();
        let b = b.clone();
        let c = c.clone();
        let d = d.clone();
        bind(get(b), move |bv| {
            let f = f.clone();
            let av = av.clone();
            let c = c.clone();
            let d = d.clone();
            bind(get(c), move |cv| {
                let f = f.clone();
                let av = av.clone();
                let bv = bv.clone();
                let d = d.clone();
                map(get(d), move |dv| f(av.clone(), bv.clone(), cv.clone(), dv))
            })
        })
    })
}

/// Reduce a slice of same-typed cells with an accumulator function.
///
/// Returns `return_(init)` for an empty slice. Takes `&[Cell<T>]` so callers
/// retain ownership of their cells.
///
/// **Extension:** Collection-level reduction not in the original model.
///
/// # Examples
///
/// ```
/// use spreadsheet::*;
///
/// let cells: Vec<_> = (1..=4).map(|i| cell_with(i)).collect();
/// assert_eq!(run(&fold_cells(&cells, 0, |acc, v| acc + v)), 10);
/// ```
pub fn fold_cells<T: Clone + 'static, A: Clone + 'static, F>(
    cells: &[Cell<T>],
    init: A,
    f: F,
) -> Exp<A>
where
    F: Fn(A, T) -> A + 'static,
{
    let f = Rc::new(f);
    cells.iter().fold(return_(init), |exp, cell| {
        let f = f.clone();
        let cell = cell.clone();
        bind(exp, move |acc| {
            let f = f.clone();
            let cell = cell.clone();
            map(get(cell), move |v| f(acc.clone(), v))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test basic propagation: changes in a cell propagate to dependent cells.
    /// This test creates three cells: a=1, b=2, c=a+b
    /// Then modifies a and b and verifies c updates correctly.
    #[test]
    fn test_propagate() {
        // Create a graph of cells using the monadic bind operation
        // three_cells : Exp<(Cell<i32>, Cell<i32>, Cell<i32>)>
        //
        // Rust difference: Need extensive cloning due to Fn closure requirements
        let three_cells = bind(cell(return_(1)), |a| {
            bind(cell(return_(2)), move |b| {
                let a_for_c = a.clone();
                let b_for_c = b.clone();
                let a_for_return = a.clone();
                let b_for_return = b.clone();
                bind(
                    cell(bind(get(a_for_c.clone()), move |a_value| {
                        bind(get(b_for_c.clone()), move |b_value| {
                            return_(a_value + b_value)
                        })
                    })),
                    move |c| return_((a_for_return.clone(), b_for_return.clone(), c)),
                )
            })
        });

        let (a, b, c) = run(&three_cells);

        // c = a + b = 1 + 2 = 3
        let c3 = run(&get(c.clone()));
        assert_eq!(c3, 3);

        // a = 100
        // So c = a + b = 100 + 2 = 102
        set(a.clone(), return_(100));
        let c102 = run(&get(c.clone()));
        assert_eq!(c102, 102);

        // a = b*b
        // b = 4
        // So c = a + b = 4*4 + 4 = 20
        set(
            a.clone(),
            bind(get(b.clone()), |b_value| return_(b_value * b_value)),
        );
        set(b.clone(), return_(4));
        let c20 = run(&get(c.clone()));
        assert_eq!(c20, 20);
    }

    /// Test propagation when cells have different types.
    /// Creates cells with mixed types: a=String, b=int, c=length(a)+b
    #[test]
    fn test_propagate_different_types() {
        // three_cells : Exp<(Cell<String>, Cell<i32>, Cell<i32>)>
        //
        // Rust difference: Need extensive cloning due to Fn closure requirements
        let three_cells = bind(cell(return_("hello".to_string())), |a| {
            bind(cell(return_(2)), move |b| {
                let a_for_c = a.clone();
                let b_for_c = b.clone();
                let a_for_return = a.clone();
                let b_for_return = b.clone();
                bind(
                    cell(bind(get(a_for_c.clone()), move |a_value| {
                        bind(get(b_for_c.clone()), move |b_value| {
                            return_(a_value.len() as i32 + b_value)
                        })
                    })),
                    move |c| return_((a_for_return.clone(), b_for_return.clone(), c)),
                )
            })
        });

        let (a, b, c) = run(&three_cells);

        // c = String::length a + b = 5 + 2 = 7
        let c7 = run(&get(c.clone()));
        assert_eq!(c7, 7);

        // b = 3
        set(b.clone(), return_(3));

        // a = "no"
        // So c = String::length a + b = 2 + 3 = 5
        set(a.clone(), return_("no".to_string()));
        let c5 = run(&get(c.clone()));
        assert_eq!(c5, 5);
    }

    /// Test that setting an unevaluated cell works correctly.
    #[test]
    fn test_set_unevaluated() {
        let a = run(&cell(return_(1)));
        set(a.clone(), return_(2));
        assert_eq!(run(&get(a)), 2);
    }

    /// Test that setting a cell correctly updates all cells that read it.
    #[test]
    fn test_set_multiple_readers() {
        let a = run(&cell(return_(1)));
        let b = run(&cell(bind(get(a.clone()), |a_value| return_(a_value + 1))));
        let c = run(&cell(bind(get(a.clone()), |a_value| return_(a_value + 2))));

        set(a.clone(), return_(2));

        assert_eq!(run(&get(b)), 3);
        assert_eq!(run(&get(c)), 4);
    }

    /// Test that setting a cell correctly updates a chain of dependent cells.
    #[test]
    fn test_set_chain() {
        let a = run(&cell(return_(1)));
        let b = run(&cell(bind(get(a.clone()), |a_value| return_(a_value + 1))));
        let c = run(&cell(bind(get(b.clone()), |b_value| return_(b_value + 1))));

        set(a.clone(), return_(2));

        assert_eq!(run(&get(c)), 4);
    }

    /// Test diamond dependency: a→b, a→c, d=b+c. Setting a propagates through both paths.
    #[test]
    fn test_diamond_dependency() {
        let a = run(&cell(return_(1)));
        let b = run(&cell(bind(get(a.clone()), |v| return_(v + 10))));
        let c = run(&cell(bind(get(a.clone()), |v| return_(v + 100))));
        let b2 = b.clone();
        let c2 = c.clone();
        let d = run(&cell(bind(get(b2), move |bv| {
            bind(get(c2.clone()), move |cv| return_(bv + cv))
        })));

        assert_eq!(run(&get(d.clone())), 112);
        set(a.clone(), return_(2));
        assert_eq!(run(&get(d)), 114);
    }

    /// Test dynamic dependency change: a flag cell controls whether c reads x or y.
    #[test]
    fn test_dynamic_dependency_change() {
        let flag = run(&cell(return_(true)));
        let x = run(&cell(return_(10)));
        let y = run(&cell(return_(20)));
        let x2 = x.clone();
        let y2 = y.clone();
        let c = run(&cell(bind(get(flag.clone()), move |f| {
            if f {
                bind(get(x2.clone()), |v| return_(v))
            } else {
                bind(get(y2.clone()), |v| return_(v))
            }
        })));

        assert_eq!(run(&get(c.clone())), 10);
        set(flag.clone(), return_(false));
        assert_eq!(run(&get(c.clone())), 20);
        set(y.clone(), return_(99));
        assert_eq!(run(&get(c)), 99);
    }

    /// Test reading the same cell twice in one expression.
    #[test]
    fn test_read_same_cell_twice() {
        let a = run(&cell(return_(5)));
        let a2 = a.clone();
        let b = run(&cell(bind(get(a2.clone()), move |x| {
            bind(get(a2.clone()), move |y| return_(x + y))
        })));

        assert_eq!(run(&get(b.clone())), 10);
        set(a.clone(), return_(3));
        assert_eq!(run(&get(b)), 6);
    }

    /// Test multiple sets without intermediate gets — only the final value matters.
    #[test]
    fn test_multiple_sets_without_gets() {
        let a = run(&cell(return_(1)));
        let b = run(&cell(bind(get(a.clone()), |v| return_(v * 10))));
        let _ = run(&get(b.clone()));

        set(a.clone(), return_(2));
        set(a.clone(), return_(3));
        set(a.clone(), return_(4));
        assert_eq!(run(&get(b)), 40);
    }

    /// Test that a cycle in the dependency graph is detected and panics.
    #[test]
    #[should_panic(expected = "Cycle detected")]
    fn test_cycle() {
        let a = run(&cell(return_(1)));
        set(
            a.clone(),
            bind(get(a.clone()), |a_value| return_(a_value + 1)),
        );
        run(&get(a));
    }

    /// Test map: apply a function to an expression result.
    #[test]
    fn test_map() {
        let a = cell_with(5);
        let result = run(&map(get(a.clone()), |v| v * 2));
        assert_eq!(result, 10);

        set(a.clone(), return_(10));
        let result = run(&map(get(a), |v| v + 1));
        assert_eq!(result, 11);
    }

    /// Test get2: read two cells as a tuple.
    #[test]
    fn test_get2() {
        let a = cell_with(3);
        let b = cell_with(4);
        let (av, bv) = run(&get2(a.clone(), b.clone()));
        assert_eq!(av, 3);
        assert_eq!(bv, 4);

        set(a.clone(), return_(10));
        let (av, bv) = run(&get2(a, b));
        assert_eq!(av, 10);
        assert_eq!(bv, 4);
    }

    /// Test get3: read three cells as a tuple.
    #[test]
    fn test_get3() {
        let a = cell_with(1);
        let b = cell_with(2);
        let c = cell_with(3);
        let (av, bv, cv) = run(&get3(a.clone(), b.clone(), c.clone()));
        assert_eq!(av, 1);
        assert_eq!(bv, 2);
        assert_eq!(cv, 3);

        set(b.clone(), return_(20));
        let (av, bv, cv) = run(&get3(a, b, c));
        assert_eq!(av, 1);
        assert_eq!(bv, 20);
        assert_eq!(cv, 3);
    }

    /// Test cell_with convenience function.
    #[test]
    fn test_cell_with() {
        let a = cell_with(42);
        assert_eq!(run(&get(a)), 42);
    }

    /// Test graph inspection methods: has_value, reads_ids, observer_ids.
    #[test]
    fn test_graph_inspection() {
        let a = cell_with(1);
        let b = cell_with(2);
        let a2 = a.clone();
        let b2 = b.clone();
        let c = run(&cell(bind(get(a2), move |av| {
            map(get(b2.clone()), move |bv| av + bv)
        })));

        // Before evaluation
        assert!(!c.has_value());
        assert!(c.reads_ids().is_empty());

        // After evaluation
        let _ = run(&get(c.clone()));
        assert!(c.has_value());
        let reads = c.reads_ids();
        assert_eq!(reads.len(), 2);
        assert!(reads.contains(&a.id()));
        assert!(reads.contains(&b.id()));

        // Check observers
        let a_observers = a.observer_ids();
        assert!(a_observers.contains(&c.id()));
        let b_observers = b.observer_ids();
        assert!(b_observers.contains(&c.id()));
    }

    /// Test Debug impls produce reasonable output.
    #[test]
    fn test_debug_impls() {
        let a = cell_with(42i32);
        let debug_str = format!("{:?}", a);
        assert!(debug_str.contains("Cell"));
        assert!(debug_str.contains("has_value"));

        let exp = return_(1);
        assert_eq!(format!("{:?}", exp), "Exp<..>");

        let ecell = a.to_ecell();
        let debug_str = format!("{:?}", ecell);
        assert!(debug_str.contains("ECell"));

        let weak = ecell.downgrade();
        let debug_str = format!("{:?}", weak);
        assert!(debug_str.contains("WeakECell"));
    }

    /// Test that get2/get3 work correctly with dependent cells.
    #[test]
    fn test_get2_in_dependent_cell() {
        let a = cell_with(3);
        let b = cell_with(4);
        let c = run(&cell(map(get2(a.clone(), b.clone()), |(av, bv)| av + bv)));

        assert_eq!(run(&get(c.clone())), 7);
        set(a.clone(), return_(10));
        assert_eq!(run(&get(c)), 14);
    }

    /// Test try_run returns Ok for normal evaluation.
    #[test]
    fn test_try_run_ok() {
        let a = cell_with(10);
        assert_eq!(try_run(&get(a)), Ok(10));
    }

    /// Test try_run returns Err(CycleError) for cyclic dependency.
    #[test]
    fn test_try_run_cycle() {
        let a = cell_with(1);
        set(a.clone(), bind(get(a.clone()), |v| return_(v + 1)));
        assert_eq!(try_run(&get(a)), Err(CycleError));
    }

    /// Test try_run is recoverable: after a cycle error, fix the cell and evaluate again.
    #[test]
    fn test_try_run_recoverable() {
        let a = cell_with(1);
        set(a.clone(), bind(get(a.clone()), |v| return_(v + 1)));
        assert!(try_run(&get(a.clone())).is_err());

        // Fix the cycle
        set(a.clone(), return_(42));
        assert_eq!(try_run(&get(a)), Ok(42));
    }

    /// Test map2: apply a function to two cell values.
    #[test]
    fn test_map2() {
        let a = cell_with(3);
        let b = cell_with(4);
        let result = run(&map2(a.clone(), b.clone(), |x, y| x + y));
        assert_eq!(result, 7);

        // Test reactivity
        let c = run(&cell(map2(a.clone(), b.clone(), |x, y| x * y)));
        assert_eq!(run(&get(c.clone())), 12);
        set(a.clone(), return_(10));
        assert_eq!(run(&get(c)), 40);
    }

    /// Test map3: apply a function to three cell values.
    #[test]
    fn test_map3() {
        let a = cell_with(1);
        let b = cell_with(2);
        let c = cell_with(3);
        let result = run(&map3(a.clone(), b.clone(), c.clone(), |x, y, z| x + y + z));
        assert_eq!(result, 6);

        // Test reactivity
        let d = run(&cell(map3(a.clone(), b.clone(), c.clone(), |x, y, z| {
            x * y * z
        })));
        assert_eq!(run(&get(d.clone())), 6);
        set(b.clone(), return_(10));
        assert_eq!(run(&get(d)), 30);
    }

    /// Test cell_from: convenience for creating dependent cells.
    #[test]
    fn test_cell_from() {
        let a = cell_with(3);
        let b = cell_from(map(get(a.clone()), |v| v * 2));
        assert_eq!(run(&get(b.clone())), 6);

        // Verify reactivity
        set(a.clone(), return_(10));
        assert_eq!(run(&get(b)), 20);
    }

    /// Test watch: callback fires on re-evaluation after invalidation.
    #[test]
    fn test_watch() {
        let a = cell_with(1);
        let log: Rc<RefCell<Vec<i32>>> = Rc::new(RefCell::new(vec![]));
        let log2 = log.clone();
        watch(&a, move |v| {
            log2.borrow_mut().push(*v);
        });

        // First get triggers evaluation → watcher fires
        assert_eq!(run(&get(a.clone())), 1);
        assert_eq!(*log.borrow(), vec![1]);

        // Set invalidates, next get re-evaluates → watcher fires
        set(a.clone(), return_(42));
        assert_eq!(run(&get(a.clone())), 42);
        assert_eq!(*log.borrow(), vec![1, 42]);
    }

    /// Test watch does NOT fire on cache hit.
    #[test]
    fn test_watch_not_on_cache_hit() {
        let a = cell_with(5);
        let count = Rc::new(std::cell::Cell::new(0u32));
        let count2 = count.clone();
        watch(&a, move |_| {
            count2.set(count2.get() + 1);
        });

        // First get: fires
        let _ = run(&get(a.clone()));
        assert_eq!(count.get(), 1);

        // Second get (cached): does NOT fire
        let _ = run(&get(a.clone()));
        assert_eq!(count.get(), 1);

        // Third get (cached): still does NOT fire
        let _ = run(&get(a.clone()));
        assert_eq!(count.get(), 1);
    }

    /// Test multiple watchers on the same cell.
    #[test]
    fn test_watch_multiple() {
        let a = cell_with(0);
        let count1 = Rc::new(std::cell::Cell::new(0u32));
        let count2 = Rc::new(std::cell::Cell::new(0u32));
        let c1 = count1.clone();
        let c2 = count2.clone();
        watch(&a, move |_| c1.set(c1.get() + 1));
        watch(&a, move |_| c2.set(c2.get() + 1));

        let _ = run(&get(a.clone()));
        assert_eq!(count1.get(), 1);
        assert_eq!(count2.get(), 1);

        set(a.clone(), return_(1));
        let _ = run(&get(a.clone()));
        assert_eq!(count1.get(), 2);
        assert_eq!(count2.get(), 2);
    }

    /// Test Display for an evaluated cell.
    #[test]
    fn test_display_evaluated() {
        let c = cell_with(42);
        let _ = run(&get(c.clone()));
        assert_eq!(format!("{c}"), "42");
    }

    /// Test Display for an unevaluated cell.
    #[test]
    fn test_display_unevaluated() {
        let c = run(&cell(return_(99)));
        assert_eq!(format!("{c}"), "<unevaluated>");
    }

    /// Test peek returns None before evaluation.
    #[test]
    fn test_peek_unevaluated() {
        let a = cell_with(1);
        assert_eq!(peek(&a), None);
    }

    /// Test peek returns Some after get.
    #[test]
    fn test_peek_after_get() {
        let a = cell_with(1);
        let _ = run(&get(a.clone()));
        assert_eq!(peek(&a), Some(1));
    }

    /// Test peek returns None after set (invalidation).
    #[test]
    fn test_peek_after_set() {
        let a = cell_with(1);
        let _ = run(&get(a.clone()));
        set(a.clone(), return_(2));
        assert_eq!(peek(&a), None);
        let _ = run(&get(a.clone()));
        assert_eq!(peek(&a), Some(2));
    }

    /// Test peek does not trigger evaluation (uses watcher to verify).
    #[test]
    fn test_peek_no_evaluation() {
        let a = cell_with(1);
        let count = Rc::new(std::cell::Cell::new(0u32));
        let count2 = count.clone();
        watch(&a, move |_| {
            count2.set(count2.get() + 1);
        });
        // peek should NOT trigger evaluation
        assert_eq!(peek(&a), None);
        assert_eq!(count.get(), 0);
    }

    /// Test unwatch removes a watcher.
    #[test]
    fn test_unwatch() {
        let a = cell_with(1);
        let count = Rc::new(std::cell::Cell::new(0u32));
        let count2 = count.clone();
        let handle = watch(&a, move |_| {
            count2.set(count2.get() + 1);
        });

        let _ = run(&get(a.clone()));
        assert_eq!(count.get(), 1);

        handle.unwatch();
        set(a.clone(), return_(2));
        let _ = run(&get(a.clone()));
        assert_eq!(count.get(), 1); // watcher removed, count unchanged
    }

    /// Test unwatch is idempotent.
    #[test]
    fn test_unwatch_idempotent() {
        let a = cell_with(1);
        let handle = watch(&a, |_: &i32| {});
        handle.unwatch();
        handle.unwatch(); // should not panic
    }

    /// Test unwatch is selective — only removes the targeted watcher.
    #[test]
    fn test_unwatch_selective() {
        let a = cell_with(1);
        let count1 = Rc::new(std::cell::Cell::new(0u32));
        let count2 = Rc::new(std::cell::Cell::new(0u32));
        let c1 = count1.clone();
        let c2 = count2.clone();
        let handle1 = watch(&a, move |_| c1.set(c1.get() + 1));
        let _handle2 = watch(&a, move |_| c2.set(c2.get() + 1));

        let _ = run(&get(a.clone()));
        assert_eq!(count1.get(), 1);
        assert_eq!(count2.get(), 1);

        handle1.unwatch(); // remove first watcher only
        set(a.clone(), return_(2));
        let _ = run(&get(a.clone()));
        assert_eq!(count1.get(), 1); // removed, no increment
        assert_eq!(count2.get(), 2); // still active
    }

    /// Test that dropping a WatchHandle does NOT remove the watcher.
    #[test]
    fn test_drop_handle_keeps_watcher() {
        let a = cell_with(1);
        let count = Rc::new(std::cell::Cell::new(0u32));
        let count2 = count.clone();
        let handle = watch(&a, move |_| {
            count2.set(count2.get() + 1);
        });
        drop(handle); // dropping does NOT auto-unwatch

        let _ = run(&get(a.clone()));
        assert_eq!(count.get(), 1); // watcher still active
    }

    /// Test batch: defers invalidation until batch returns.
    #[test]
    fn test_batch_basic() {
        let a = cell_with(1);
        let b = cell_with(2);
        let a2 = a.clone();
        let b2 = b.clone();
        let c = run(&cell(map2(a2, b2, |x, y| x + y)));
        let _ = run(&get(c.clone()));

        batch(|| {
            set(a.clone(), return_(10));
            // Inside batch, c is not yet invalidated
            // (its cached value may still be present)
            set(b.clone(), return_(20));
        });
        assert_eq!(run(&get(c)), 30);
    }

    /// Test batch with multiple sets to the same cell.
    #[test]
    fn test_batch_multiple_sets_same_cell() {
        let a = cell_with(1);
        let a2 = a.clone();
        let b = run(&cell(bind(get(a2), |v| return_(v * 10))));
        let _ = run(&get(b.clone()));

        batch(|| {
            set(a.clone(), return_(2));
            set(a.clone(), return_(3));
            set(a.clone(), return_(4));
        });
        assert_eq!(run(&get(b)), 40);
    }

    /// Test nested batch: inner batch does not flush early.
    #[test]
    fn test_batch_nested() {
        let a = cell_with(1);
        let b = cell_with(2);
        let a2 = a.clone();
        let b2 = b.clone();
        let c = run(&cell(map2(a2, b2, |x, y| x + y)));
        let _ = run(&get(c.clone()));

        batch(|| {
            set(a.clone(), return_(10));
            batch(|| {
                set(b.clone(), return_(20));
            });
            // Inner batch returned, but outer is still open
        });
        assert_eq!(run(&get(c)), 30);
    }

    /// Test batch with diamond dependency.
    #[test]
    fn test_batch_diamond() {
        let a = cell_with(1);
        let b = run(&cell(bind(get(a.clone()), |v| return_(v + 10))));
        let c = run(&cell(bind(get(a.clone()), |v| return_(v + 100))));
        let b2 = b.clone();
        let c2 = c.clone();
        let d = run(&cell(bind(get(b2), move |bv| {
            bind(get(c2.clone()), move |cv| return_(bv + cv))
        })));
        let _ = run(&get(d.clone()));

        batch(|| {
            set(a.clone(), return_(5));
        });
        assert_eq!(run(&get(d)), 5 + 10 + 5 + 100);
    }

    /// Test batch returns the closure's return value.
    #[test]
    fn test_batch_return_value() {
        let result = batch(|| 42);
        assert_eq!(result, 42);
    }

    /// Test get4: read four cells as a tuple.
    #[test]
    fn test_get4() {
        let a = cell_with(1);
        let b = cell_with(2);
        let c = cell_with(3);
        let d = cell_with(4);
        let (av, bv, cv, dv) = run(&get4(a.clone(), b.clone(), c.clone(), d.clone()));
        assert_eq!((av, bv, cv, dv), (1, 2, 3, 4));

        set(c.clone(), return_(30));
        let (av, bv, cv, dv) = run(&get4(a, b, c, d));
        assert_eq!((av, bv, cv, dv), (1, 2, 30, 4));
    }

    /// Test map4: apply a function to four cell values.
    #[test]
    fn test_map4() {
        let a = cell_with(1);
        let b = cell_with(2);
        let c = cell_with(3);
        let d = cell_with(4);
        let result = run(&map4(
            a.clone(),
            b.clone(),
            c.clone(),
            d.clone(),
            |w, x, y, z| w + x + y + z,
        ));
        assert_eq!(result, 10);
    }

    /// Test map4 reactivity after set.
    #[test]
    fn test_map4_reactive() {
        let a = cell_with(1);
        let b = cell_with(2);
        let c = cell_with(3);
        let d = cell_with(4);
        let e = run(&cell(map4(
            a.clone(),
            b.clone(),
            c.clone(),
            d.clone(),
            |w, x, y, z| w * x * y * z,
        )));
        assert_eq!(run(&get(e.clone())), 24);
        set(d.clone(), return_(10));
        assert_eq!(run(&get(e)), 60);
    }

    /// Test fold_cells with an empty slice returns init.
    #[test]
    fn test_fold_cells_empty() {
        let cells: Vec<Cell<i32>> = vec![];
        let result = run(&fold_cells(&cells, 42, |acc, v| acc + v));
        assert_eq!(result, 42);
    }

    /// Test fold_cells: sum of 4 cells.
    #[test]
    fn test_fold_cells_sum() {
        let cells: Vec<_> = (1..=4).map(|i| cell_with(i)).collect();
        let result = run(&fold_cells(&cells, 0, |acc, v| acc + v));
        assert_eq!(result, 10);
    }

    /// Test fold_cells reactivity: update propagation.
    #[test]
    fn test_fold_cells_reactive() {
        let cells: Vec<_> = (1..=3).map(|i| cell_with(i)).collect();
        let sum = run(&cell(fold_cells(&cells, 0, |acc, v| acc + v)));
        assert_eq!(run(&get(sum.clone())), 6);

        set(cells[1].clone(), return_(20));
        assert_eq!(run(&get(sum)), 24); // 1 + 20 + 3
    }

    /// Test map_cells! with a single cell.
    #[test]
    fn test_map_cells_single() {
        let a = cell_with(5);
        let result = run(&map_cells!(a, |x| x * 3));
        assert_eq!(result, 15);
    }

    /// Test map_cells! with two cells (matches map2).
    #[test]
    fn test_map_cells_two() {
        let a = cell_with(3);
        let b = cell_with(4);
        let result = run(&map_cells!(a, b, |x, y| x + y));
        assert_eq!(result, 7);
    }

    /// Test map_cells! with three cells (matches map3).
    #[test]
    fn test_map_cells_three() {
        let a = cell_with(1);
        let b = cell_with(2);
        let c = cell_with(3);
        let result = run(&map_cells!(a, b, c, |x, y, z| x + y + z));
        assert_eq!(result, 6);
    }

    /// Test map_cells! with four cells.
    #[test]
    fn test_map_cells_four() {
        let a = cell_with(1);
        let b = cell_with(2);
        let c = cell_with(3);
        let d = cell_with(4);
        let result = run(&map_cells!(a, b, c, d, |w, x, y, z| w + x + y + z));
        assert_eq!(result, 10);
    }

    /// Test map_cells! reactivity and that callers retain cell ownership.
    #[test]
    fn test_map_cells_reactive() {
        let a = cell_with(1);
        let b = cell_with(2);
        let c = cell_with(3);
        let e = run(&cell(map_cells!(a, b, c, |x, y, z| x + y + z)));
        assert_eq!(run(&get(e.clone())), 6);

        // Callers retain ownership — the macro auto-clones
        set(b.clone(), return_(20));
        assert_eq!(run(&get(e)), 24); // 1 + 20 + 3
    }

    mod proptests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn prop_set_then_get(v: i16) {
                let a = run(&cell(return_(v)));
                set(a.clone(), return_(v));
                assert_eq!(run(&get(a)), v);
            }

            #[test]
            fn prop_dependent_cell_updates(v: i16, offset: i16) {
                let a = run(&cell(return_(0i16)));
                let a2 = a.clone();
                let b = run(&cell(bind(get(a2), move |a_val| {
                    return_(a_val.wrapping_add(offset))
                })));
                set(a.clone(), return_(v));
                assert_eq!(run(&get(b)), v.wrapping_add(offset));
            }

            #[test]
            fn prop_chain_propagation(v: i16, d1: i16, d2: i16) {
                let a = run(&cell(return_(0i16)));
                let a2 = a.clone();
                let b = run(&cell(bind(get(a2), move |av| {
                    return_(av.wrapping_add(d1))
                })));
                let b2 = b.clone();
                let c = run(&cell(bind(get(b2), move |bv| {
                    return_(bv.wrapping_add(d2))
                })));
                set(a.clone(), return_(v));
                assert_eq!(run(&get(c)), v.wrapping_add(d1).wrapping_add(d2));
            }

            #[test]
            fn prop_diamond_consistency(v: i16, x: i16, y: i16) {
                let a = run(&cell(return_(0i16)));
                let a2 = a.clone();
                let b = run(&cell(bind(get(a2), move |av| {
                    return_(av.wrapping_add(x))
                })));
                let a3 = a.clone();
                let c = run(&cell(bind(get(a3), move |av| {
                    return_(av.wrapping_add(y))
                })));
                let b2 = b.clone();
                let c2 = c.clone();
                let d = run(&cell(bind(get(b2), move |bv| {
                    bind(get(c2.clone()), move |cv| return_(bv.wrapping_add(cv)))
                })));
                set(a.clone(), return_(v));
                let expected = v.wrapping_add(x).wrapping_add(v.wrapping_add(y));
                assert_eq!(run(&get(d)), expected);
            }

            #[test]
            fn prop_multiple_sets_collapse(v1: i16, v2: i16, v3: i16) {
                let a = run(&cell(return_(0i16)));
                let a2 = a.clone();
                let b = run(&cell(bind(get(a2), |av| return_(av))));
                let _ = run(&get(b.clone()));
                set(a.clone(), return_(v1));
                set(a.clone(), return_(v2));
                set(a.clone(), return_(v3));
                assert_eq!(run(&get(b)), v3);
            }

            #[test]
            fn prop_dynamic_dependency(flag in proptest::bool::ANY, xv: i16, yv: i16) {
                let f = run(&cell(return_(flag)));
                let x = run(&cell(return_(xv)));
                let y = run(&cell(return_(yv)));
                let x2 = x.clone();
                let y2 = y.clone();
                let c = run(&cell(bind(get(f.clone()), move |fl| {
                    if fl {
                        bind(get(x2.clone()), |v| return_(v))
                    } else {
                        bind(get(y2.clone()), |v| return_(v))
                    }
                })));
                let expected = if flag { xv } else { yv };
                assert_eq!(run(&get(c)), expected);
            }

            #[test]
            fn prop_double_read(v: i16) {
                let a = run(&cell(return_(v)));
                let a2 = a.clone();
                let b = run(&cell(bind(get(a2.clone()), move |x| {
                    bind(get(a2.clone()), move |y| return_(x.wrapping_add(y)))
                })));
                assert_eq!(run(&get(b)), v.wrapping_add(v));
            }

            #[test]
            fn prop_get_is_idempotent(v: i16) {
                let a = run(&cell(return_(v)));
                let first = run(&get(a.clone()));
                let second = run(&get(a));
                assert_eq!(first, second);
            }

            #[test]
            fn prop_cycle_always_panics(v: i16) {
                let a = run(&cell(return_(v)));
                set(a.clone(), bind(get(a.clone()), |av| return_(av.wrapping_add(1))));
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(&get(a));
                }));
                prop_assert!(result.is_err());
            }
        }
    }
}
