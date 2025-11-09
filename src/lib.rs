//! A reactive spreadsheet implementation using a monadic dataflow model.
//!
//! This implementation is based on the architecture described in
//! ["How to implement a spreadsheet"](https://semantic-domain.blogspot.com/2015/07/how-to-implement-spreadsheet.html).
//!
//! The core idea is that cells are mutable containers holding expressions that can depend on other cells.
//! Changes automatically propagate through the dependency graph via bidirectional tracking.

use std::cell::RefCell;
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

/// Create a pure expression that returns a value with no dependencies.
/// This is the monadic `return` operation.
///
/// Rust difference from OCaml: Requires T: Clone because Fn closures can be called
/// multiple times, so the value must be cloneable.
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
pub fn run<T>(exp: &Exp<T>) -> T {
    exp.run_inner().0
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
}

impl<T: Clone + 'static> CellTrait for RefCell<CellInner<T>> {
    fn id(&self) -> usize {
        self.borrow().id
    }

    fn invalidate(&self) {
        let mut inner = self.borrow_mut();

        // Get the lists before clearing them (we need to iterate)
        let observers = std::mem::take(&mut inner.observers);
        let reads = std::mem::take(&mut inner.reads);

        // Clear the cached value
        inner.value = None;

        // Drop the borrow before recursing
        drop(inner);

        // Remove ourselves from each dependency's observer list
        let self_id = self.borrow().id;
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
pub fn cell<T: Clone + 'static>(exp: Exp<T>) -> Exp<Cell<T>> {
    Exp::new(move || {
        let cell = Cell {
            inner: Rc::new(RefCell::new(CellInner {
                code: exp.clone(),
                value: None,
                reads: vec![],
                observers: vec![],
                id: new_cell_id(),
            })),
        };
        (cell, vec![])
    })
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
/// Rust difference from OCaml: We must carefully manage RefCell borrows to avoid panics.
/// We clone the code expression before dropping the borrow, then re-acquire the borrow later.
pub fn get<T: Clone + 'static>(cell: Cell<T>) -> Exp<T> {
    Exp::new(move || {
        let inner = cell.inner.borrow();

        // Check if we have a cached value
        if let Some(ref value) = inner.value {
            let result = value.clone();
            let ecell = cell.to_ecell();
            drop(inner); // Release borrow
            return (result, vec![ecell]);
        }

        // No cached value, need to evaluate
        // Clone the code so we can run it without holding the borrow
        let code = inner.code.clone();
        drop(inner); // Must drop before evaluating (evaluation might access other cells)

        // Evaluate the expression
        let (value, deps) = code.run_inner();

        // Cache the value and register as observer
        let mut inner = cell.inner.borrow_mut();
        inner.value = Some(value.clone());
        inner.reads = deps.clone();

        // Register ourselves as an observer of our dependencies
        let weak_self = cell.to_ecell().downgrade();
        drop(inner); // Drop before calling add_observer (which borrows dependents)

        for dep in &deps {
            dep.0.add_observer(weak_self.clone());
        }

        (value, vec![cell.to_ecell()])
    })
}

/// Set a cell's expression to a new value and invalidate all dependents.
///
/// This operation:
/// 1. Updates the cell's code to the new expression
/// 2. Invalidates the cell, triggering the cascade to all observers
pub fn set<T: Clone + 'static>(cell: Cell<T>, exp: Exp<T>) {
    cell.inner.borrow_mut().code = exp;
    cell.inner.invalidate();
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

    /// Test that a cycle in the dependency graph leads to a stack overflow.
    ///
    /// Rust difference from OCaml: Stack overflow in Rust is a fatal error that aborts
    /// the process, not a catchable exception. In OCaml, Stack_overflow can be caught
    /// with exception handling. This test is marked #[ignore] because it will abort
    /// the test process. You can run it manually with: cargo test test_cycle -- --ignored
    #[test]
    #[ignore]
    fn test_cycle() {
        let a = run(&cell(return_(1)));
        set(
            a.clone(),
            bind(get(a.clone()), |a_value| return_(a_value + 1)),
        );
        // This should cause infinite recursion and stack overflow
        let _ = run(&get(a));
    }
}
