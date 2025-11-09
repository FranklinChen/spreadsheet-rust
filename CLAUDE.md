# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Overview

This is a Rust implementation of a reactive spreadsheet system based on the dataflow architecture described in ["How to implement a spreadsheet"](https://semantic-domain.blogspot.com/2015/07/how-to-implement-spreadsheet.html). The reference implementation is in OCaml at `/Users/chen/spreadsheet-ocaml`.

The system implements a **monadic dataflow programming model** where cells contain expressions that can dynamically depend on other cells. Changes automatically propagate through the dependency graph via bidirectional tracking.

## Development Commands

### Building and Testing
```bash
# Check code without building
cargo check

# Run all tests
cargo test

# Run a specific test
cargo test test_name

# Run tests with output
cargo test -- --nocapture

# Build release version
cargo build --release
```

### Code Quality
```bash
# Format code
cargo fmt

# Run linter
cargo clippy

# Run linter with all warnings
cargo clippy -- -W clippy::all

# Generate documentation
cargo doc --no-deps

# Generate and open documentation
cargo doc --no-deps --open
```

## Core Architecture

### Cell Structure
Each `Cell<T>` is a mutable container with:
- **code**: The expression (`Exp<T>`) defining the cell's computation
- **value**: `Option<T>` for memoization (cached result)
- **reads**: Vec of cells read during evaluation (dependencies)
- **observers**: Vec of cells that depend on this cell (inverse dependencies)
- **id**: Unique identifier for dependency tracking

### Monadic Expression Type
`Exp<T>` represents a computation that:
- Returns a value of type `T`
- Tracks which cells were read during computation (dependency list)
- Implemented as a closure/thunk: `FnOnce() -> (T, Vec<ECell>)`

Key operations:
- `return(v)`: Pure value with no dependencies
- `>>=` (bind): Sequence computations, merging dependency lists
- `cell(exp)`: Create a new cell with given expression
- `get(c)`: Read a cell's value (with memoization and dependency tracking)
- `set(c, exp)`: Update cell's expression and invalidate dependents
- `run(exp)`: Execute expression and return result

### Change Propagation Algorithm

**Invalidation cascade** on `set(c, exp)`:
1. Update cell's code to new expression
2. Clear cached value (`value = None`)
3. Clear reads and observers lists
4. Remove self from each dependency's observer list
5. Recursively invalidate all observers (dependents)

The bidirectional tracking (`reads` + `observers`) ensures that changes propagate correctly through the entire dependency graph.

### Type Erasure Pattern
`ECell` (existential cell) wraps `Cell<T>` to allow heterogeneous collections of cells with different types. Uses an enum or trait object to maintain type-safe operations while enabling dynamic dependency graphs.

## Reference Implementation Notes

The OCaml implementation in `~/spreadsheet-ocaml` contains:

### Tests to Mirror
- `test/test_spreadsheet.ml`:
  - Basic propagation with numeric cells
  - Multi-type cells (string, int)
  - Chain reactions through dependency graph

- `test/test_spreadsheet_extra.ml`:
  - Cycle detection (should cause stack overflow)
  - Setting unevaluated cells
  - Multiple readers of same cell
  - Chain of dependent cells

### Key Implementation Details
- Union operation for merging dependency lists (deduplicates by cell ID)
- Global counter for generating unique cell IDs
- Lazy evaluation: cells compute values on first `get`, cache until invalidated
- Observers are notified during `get` (when dependencies are established)

## Rust-Specific Considerations

### Interior Mutability
Use `RefCell<T>` or `Rc<RefCell<T>>` for the mutable fields in `Cell`:
- `code`, `value`, `reads`, `observers` all need interior mutability
- Cells are shared across the dependency graph

### Ownership and Lifetimes
- Use `Rc<RefCell<Cell<T>>>` for shared ownership
- `Weak<RefCell<Cell<T>>>` may be needed to prevent reference cycles
- Consider arena allocation patterns for the cell graph

### Monad Implementation
Follow Rust conventions:
- Use a `Cell` type with methods instead of free functions
- Implement `bind` as a method or using combinators
- Consider using trait-based approach for the expression monad
- May use `Box<dyn Fn()>` for storing closures in cells

### Testing
Mirror all OCaml tests using `#[test]` functions. The cycle test should verify infinite recursion/stack overflow behavior (may need `#[should_panic]` attribute or explicit stack depth checking).

## CI Configuration

GitHub Actions (`.github/workflows/ci.yml`) runs on push to main and PRs:
- `cargo check`
- `cargo doc --no-deps`
- `cargo test`
- `cargo build --release`

All checks must pass before merging.

## Detailed Rust vs OCaml Implementation Differences

This section documents all the ways the Rust implementation differs from the OCaml reference implementation, with rationale for each decision.

### 1. Expression Closures: Fn vs FnOnce

**OCaml**: Uses thunks `unit -> ('a * ecell list)` that can be called multiple times naturally.

**Rust**: Uses `Rc<dyn Fn() -> (T, Vec<ECell>)>` instead of `FnOnce`.

**Rationale**: Cells must re-evaluate their expressions after invalidation. In OCaml, this is implicit. In Rust, we initially tried `FnOnce` but discovered that expressions must be callable multiple times. Changed to `Fn` and wrapped in `Rc` for cloning.

**Consequences**:
- All captured values must be `Clone`
- Added `Clone` bounds on `T: Clone + 'static`
- More `.clone()` calls in user code
- Expressions themselves must be cloneable via `Rc`

### 2. Reference Cycle Prevention

**OCaml**: Garbage collector handles cycles automatically.

**Rust**: Use `Weak<dyn CellTrait>` for observers list.

**Rationale**: Bidirectional dependency tracking creates reference cycles:
- Cell A reads Cell B → A's `reads` contains `Rc` to B
- Cell B observed by A → B's `observers` should NOT contain `Rc` to A

**Solution**:
- `reads: Vec<ECell>` uses strong `Rc` (cells own their dependencies)
- `observers: Vec<WeakECell>` uses `Weak` (observers don't prevent cleanup)
- During invalidation, upgrade `Weak` → `Rc` temporarily
- Dead observers (failed upgrade) are automatically skipped

**Consequences**:
- Manual memory management strategy required
- `WeakECell` type needed with `upgrade()` method
- Invalidation must handle upgrade failures gracefully

### 3. Interior Mutability and Borrow Management

**OCaml**: Mutable fields in records are straightforward.

**Rust**: Use `Rc<RefCell<CellInner<T>>>` structure.

**Rationale**: Cells are shared across the dependency graph AND need mutation. Rust's ownership rules require interior mutability pattern.

**Borrow Management Strategy**:
```rust
// CORRECT: Drop borrow before recursion
let inner = cell.borrow();
let code = inner.code.clone();
drop(inner);  // Critical: release borrow
code.run_inner();  // May access other cells

// WRONG: Holding borrow during recursion causes panic
let inner = cell.borrow();
inner.code.run_inner();  // Panic if this accesses same cell!
```

**Consequences**:
- Strategic `drop()` calls throughout implementation
- Clone data before recursive operations
- Runtime panics possible if borrows not managed carefully
- Comments documenting borrow management strategy

### 4. Type Erasure for Heterogeneous Dependencies

**OCaml**: Uses existential types `Pack : 'a cell -> ecell` naturally.

**Rust**: Define `trait CellTrait` with `Rc<dyn CellTrait>` for type erasure.

**Rationale**: Dependency lists must hold cells of different types (e.g., `Cell<i32>` and `Cell<String>`). Rust requires explicit trait objects for heterogeneous collections.

**Implementation**:
- `CellTrait` provides `id()`, `invalidate()`, `add_observer()`, `remove_observer()`
- `ECell` wraps `Rc<dyn CellTrait>`
- `WeakECell` wraps `Weak<dyn CellTrait>`
- `impl<T: Clone + 'static> CellTrait for RefCell<CellInner<T>>`

**Consequences**:
- More verbose type signatures
- Dynamic dispatch for trait methods
- Trait must be object-safe (no generic methods)

### 5. Clone Bounds Everywhere

**OCaml**: Polymorphism without constraints.

**Rust**: `T: Clone + 'static` bounds on almost all types.

**Rationale**:
- `Clone`: Required because `Fn` closures can be called multiple times
- `'static`: Closures must not contain references (expressions stored indefinitely)

**Affected APIs**:
- `return_<T: Clone + 'static>`
- `cell<T: Clone + 'static>`
- `get<T: Clone + 'static>`
- `set<T: Clone + 'static>`

**Consequences**:
- Cannot use references in cells (only owned data)
- More heap allocations (cloning instead of sharing)
- More restrictive than OCaml version

### 6. Explicit Cloning in Tests

**OCaml**: Variables can be used multiple times in different contexts.

**Rust**: Must clone cells when captured by multiple closures.

**Example**:
```rust
// OCaml: implicit
let three_cells =
  cell (return 1) >>= fun a ->
  cell (return 2) >>= fun b ->
  cell (get a >>= fun av -> get b >>= fun bv -> return (av + bv)) >>= fun c ->
  return (a, b, c)

// Rust: explicit cloning
let three_cells = bind(cell(return_(1)), |a| {
    bind(cell(return_(2)), move |b| {
        let a_for_c = a.clone();       // Clone for cell c
        let b_for_c = b.clone();
        let a_for_return = a.clone();  // Clone for return value
        let b_for_return = b.clone();
        bind(
            cell(bind(get(a_for_c.clone()), move |a_val| {
                bind(get(b_for_c.clone()), move |b_val| {
                    return_(a_val + b_val)
                })
            })),
            move |c| return_((a_for_return.clone(), b_for_return.clone(), c)),
        )
    })
});
```

**Consequences**:
- More verbose test code
- Easy to make mistakes with closure captures
- Comments needed to explain cloning strategy

### 7. Stack Overflow Handling

**OCaml**: `Stack_overflow` exception can be caught with `Alcotest.check_raises`.

**Rust**: Stack overflow is a fatal error that aborts the process.

**Rationale**: Rust treats stack overflow as unrecoverable. Cannot be caught with `catch_unwind`.

**Solution**: Mark cycle test with `#[ignore]`:
```rust
#[test]
#[ignore]
fn test_cycle() {
    // Run manually with: cargo test test_cycle -- --ignored
}
```

**Consequences**:
- Cannot automatically verify cycle detection in test suite
- Test must be run manually to demonstrate behavior
- Documentation explains how to run ignored test

### 8. Run Function Signature

**OCaml**: `run : 'a exp -> 'a` consumes the expression.

**Rust**: `run<T>(exp: &Exp<T>) -> T` takes a reference.

**Rationale**: Expressions are cloneable via `Rc`, so taking by reference is idiomatic. Avoids forcing callers to clone.

**Consequences**:
- More ergonomic API
- `&three_cells` instead of `three_cells.clone()`
- Consistent with Rust conventions

### 9. AtomicUsize for ID Counter

**OCaml**: Simple mutable ref `r : int ref`.

**Rust**: `static CELL_ID_COUNTER: AtomicUsize`.

**Rationale**: Global mutable state requires careful handling in Rust. `AtomicUsize` provides thread-safe increment even though implementation is single-threaded.

**Consequences**:
- Future-proof for potential parallelization
- Slightly more complex than necessary for current use
- Uses `Ordering::SeqCst` for simplicity

### 10. Union Function Implementation

**OCaml**: Recursive list processing with `List.exists`.

**Rust**: Iterative with `Vec::push` and `Iterator::any`.

**Rationale**: Rust prefers iterators over recursion. More efficient and idiomatic.

**Implementation**:
```rust
fn union(mut xs: Vec<ECell>, ys: Vec<ECell>) -> Vec<ECell> {
    for y in ys {
        let y_id = y.id();
        if !xs.iter().any(|x| x.id() == y_id) {
            xs.push(y);
        }
    }
    xs
}
```

**Consequences**:
- O(n*m) complexity (same as OCaml)
- Could be optimized with `HashSet` but kept simple to match OCaml

## Summary of Memory Management Strategy

The Rust implementation's memory management relies on:

1. **Rc for shared ownership**: Cells are shared across dependency graph
2. **Weak for cycle breaking**: Observers use weak references to prevent leaks
3. **RefCell for interior mutability**: Enables mutation of shared cells
4. **Strategic borrow releases**: Drop borrows before recursive operations
5. **Clone for Fn closures**: All captured values must be cloneable
6. **Type erasure for heterogeneity**: Trait objects enable mixed-type dependencies

This strategy successfully implements the reactive spreadsheet model while satisfying Rust's ownership rules and preventing memory leaks.

## Concurrency Considerations

### Current Limitations

**This implementation is NOT thread-safe.** It uses single-threaded primitives throughout:

1. **`Rc<RefCell<...>>`** - Neither `Send` nor `Sync`
   - `Rc`: Reference counting without atomic operations (not thread-safe)
   - `RefCell`: Runtime borrow checking with non-atomic counters
   - **Result**: Cannot send cells across thread boundaries

2. **Proof via compiler**:
```rust
let a = run(&cell(return_(1)));
std::thread::spawn(move || {
    set(a, return_(2));  // ERROR: `Rc` cannot be sent between threads
});
```

3. **Why `AtomicUsize` for IDs?**
   - Future-proofing and good practice
   - Negligible performance cost
   - Makes thread-safety requirements explicit

### Architectural Changes Required for Thread Safety

#### Option 1: Coarse-Grained Locking (Simplest)

**Changes needed:**
```rust
use std::sync::{Arc, Mutex};

// Replace Rc → Arc, RefCell → Mutex
type Cell<T> = Arc<Mutex<CellInner<T>>>;

// All operations lock the entire cell
fn get<T: Clone + Send + Sync + 'static>(cell: Cell<T>) -> Exp<T> {
    Exp::new(move || {
        let mut inner = cell.lock().unwrap();  // Lock entire cell
        // ... rest of get logic
    })
}
```

**Trade-offs:**
- ✅ Simple to implement (mechanical replacement)
- ✅ Correct by construction (mutex ensures mutual exclusion)
- ❌ Poor concurrency (locks entire cell during evaluation)
- ❌ Deadlock risk (if `get()` calls `get()` on same cell)
- ❌ 10-100x slower due to lock contention

**Deadlock scenario:**
```rust
// Cell A's expression reads cell A - DEADLOCK!
set(a.clone(), bind(get(a.clone()), |v| return_(v + 1)));
run(&get(a));  // Locks A, tries to lock A again → deadlock
```

#### Option 2: Fine-Grained Locking (Better Performance)

**Changes needed:**
```rust
struct CellInner<T> {
    code: Arc<Mutex<Exp<T>>>,           // Lock per field
    value: Arc<Mutex<Option<T>>>,
    reads: Arc<Mutex<Vec<ECell>>>,
    observers: Arc<Mutex<Vec<WeakECell>>>,
    id: usize,  // No lock needed (immutable)
}
```

**Trade-offs:**
- ✅ Better concurrency (independent fields can be accessed in parallel)
- ✅ Smaller critical sections
- ❌ More complex code (multiple locks to coordinate)
- ❌ Deadlock risk increases (must establish lock ordering)
- ❌ Still recursive locking issues

**Lock ordering problem:**
```rust
// Must always acquire locks in consistent order to avoid deadlock
// E.g., always lock cells by ascending ID
fn invalidate_with_locking(cell: &ECell) {
    let observers = {
        let inner = cell.lock_observers();  // Lock 1
        inner.clone()
    };  // Release before recursing

    for obs in observers {
        if obs.id() < cell.id() {  // Enforce ordering
            // Risk of deadlock if not careful!
        }
    }
}
```

#### Option 3: Read-Write Locks (Optimized for Read-Heavy)

**Changes needed:**
```rust
use std::sync::RwLock;

type Cell<T> = Arc<RwLock<CellInner<T>>>;

fn get<T: Clone + Send + Sync + 'static>(cell: Cell<T>) -> Exp<T> {
    Exp::new(move || {
        // Try read lock first (allows concurrent reads)
        if let Some(value) = cell.read().unwrap().value.clone() {
            return (value, vec![cell.to_ecell()]);
        }

        // Need write lock to evaluate and cache
        let mut inner = cell.write().unwrap();
        // ... evaluate and cache
    })
}
```

**Trade-offs:**
- ✅ Multiple readers can access cached values concurrently
- ✅ Better performance for read-heavy workloads
- ❌ Writer starvation possible
- ❌ Still have recursive locking issues
- ❌ Upgrade from read → write lock is tricky (not atomic)

#### Option 4: Lock-Free with Atomic Operations (Most Complex)

**Fundamental challenges:**
```rust
// The invalidation cascade is inherently sequential:
// 1. Cell A changes
// 2. Must invalidate all observers
// 3. Which must invalidate their observers
// 4. This is a graph traversal - hard to make lock-free

// Observer list updates require careful synchronization:
struct CellInner<T> {
    // How to atomically:
    // - Add observer to dependency's list
    // - Remove from old dependencies
    // - Update reads list
    // All while other threads may be modifying?
}
```

**Why lock-free is hard here:**
1. **Complex multi-step operations**: Invalidation touches many cells
2. **ABA problem**: Observer lists change during traversal
3. **Memory reclamation**: When to free invalidated cells?
4. **Ordering guarantees**: Ensure all observers see invalidation

**Would require:**
- Atomic smart pointers (not in stable Rust)
- Hazard pointers or epoch-based reclamation
- Careful use of memory ordering (`Acquire`, `Release`, `SeqCst`)
- Completely different algorithm design

### Fundamental Algorithm Limitations

**The invalidation cascade is inherently non-parallelizable:**

```rust
// This sequence MUST be atomic from external observers' perspective:
set(a, new_expr);
// 1. Update a's code
// 2. Clear a's value
// 3. Clear a's dependencies
// 4. Invalidate all of a's observers recursively

// If another thread reads during this process:
let v = run(&get(c));  // What value should this see?
// - Old cached value (stale)?
// - New value (but dependencies not updated yet)?
// - Error (inconsistent state)?
```

**The OCaml reference implementation makes no attempt to support concurrency** because:
1. The algorithm assumes single-threaded execution
2. Intermediate states are not meaningful
3. Linearizability is hard to define for this operation

### Recommended Approaches for Concurrent Use

#### Approach 1: External Synchronization (Simplest)

**Wrap the entire spreadsheet in a mutex:**
```rust
struct ThreadSafeSpreadsheet {
    cells: Mutex<HashMap<String, ECell>>,
}

impl ThreadSafeSpreadsheet {
    fn with_cell<F, R>(&self, name: &str, f: F) -> R
    where
        F: FnOnce(&ECell) -> R,
    {
        let cells = self.cells.lock().unwrap();
        f(cells.get(name).unwrap())
    }
}
```

**Trade-offs:**
- ✅ Simple and correct
- ✅ No deadlocks
- ❌ No concurrency within spreadsheet operations
- ✅ Acceptable if spreadsheet operations are rare

#### Approach 2: Copy-on-Write (Best for mostly-read workloads)

**Immutable snapshots:**
```rust
use std::sync::Arc;

struct SpreadsheetSnapshot {
    cells: Arc<HashMap<String, CellSnapshot>>,
}

// Reads use snapshots (no locking)
// Writes create new snapshot (cheap if using persistent data structures)
```

**Trade-offs:**
- ✅ Lock-free reads
- ✅ Consistent snapshots
- ❌ Memory overhead (multiple versions)
- ❌ Writes still need synchronization

#### Approach 3: Actor Model (Most Scalable)

**Each cell is an actor:**
```rust
// Use tokio or actix
struct CellActor<T> {
    inner: CellInner<T>,
}

impl<T> Actor for CellActor<T> {
    fn handle(&mut self, msg: CellMessage) {
        match msg {
            CellMessage::Get(reply) => { /* ... */ }
            CellMessage::Set(expr) => { /* ... */ }
            CellMessage::Invalidate => { /* ... */ }
        }
    }
}
```

**Trade-offs:**
- ✅ Natural concurrency model
- ✅ No shared mutable state
- ✅ Message passing avoids deadlocks
- ❌ Completely different architecture
- ❌ Overhead of message passing
- ❌ Complex lifecycle management

### Conclusion

**For production concurrent use, choose based on workload:**

1. **Rare updates, many reads** → External mutex (simplest)
2. **Frequent reads, occasional updates** → RwLock or copy-on-write
3. **High concurrency required** → Actor model (major rewrite)
4. **Maximum performance** → Lock-free (research project)

**The current single-threaded implementation is intentionally simple** and matches the OCaml reference. Thread safety was sacrificed for clarity and performance in the single-threaded case.

**Adding thread safety is not a simple change** - it requires fundamental architectural decisions about:
- Granularity of locking
- Consistency guarantees during updates
- Performance trade-offs
- Acceptable failure modes (deadlock, contention, etc.)
