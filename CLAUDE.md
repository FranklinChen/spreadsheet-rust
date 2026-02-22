# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Overview

Rust implementation of a reactive spreadsheet using a monadic dataflow model, based on ["How to implement a spreadsheet"](https://semantic-domain.blogspot.com/2015/07/how-to-implement-spreadsheet.html). Port of the [OCaml reference implementation](https://github.com/FranklinChen/spreadsheet-ocaml). Zero external dependencies, single-file library (`src/lib.rs`, ~1100 lines including tests).

## Development Commands

```bash
cargo check                    # Type-check without building
cargo test                     # Run all tests
cargo test test_name           # Run a specific test
cargo test -- --nocapture      # Run tests with stdout
cargo fmt                      # Format code
cargo clippy                   # Lint
cargo build --release          # Release build
cargo bench                    # Run benchmarks (benches/)
```

CI runs `cargo check`, `cargo doc --no-deps`, `cargo test`, and `cargo build --release` on push to main and all PRs.

## Architecture

### Core Types (all in `src/lib.rs`)

- **`Exp<T>`** — Monadic expression: `Rc<dyn Fn() -> (T, Vec<ECell>)>`. Returns a value plus a list of cell dependencies. Uses `Fn` (not `FnOnce`) because expressions must be re-evaluable after invalidation.

- **`Cell<T>`** — Reactive cell: `Rc<RefCell<CellInner<T>>>`. Contains `code` (expression), `value` (cached result), `reads` (dependencies, strong refs), `observers` (dependents, weak refs), and `id`.

- **`ECell` / `WeakECell`** — Type-erased cell references via `CellTrait` trait object. `ECell` uses `Rc<dyn CellTrait>` (strong, for `reads`), `WeakECell` uses `Weak<dyn CellTrait>` (weak, for `observers` to break reference cycles).

### Public API

| Function | Signature | Purpose |
|----------|-----------|---------|
| `return_` | `(T) -> Exp<T>` | Pure value, no dependencies |
| `bind` | `(Exp<T>, Fn(T) -> Exp<U>) -> Exp<U>` | Monadic sequencing, merges deps |
| `run` | `(&Exp<T>) -> T` | Execute expression, return value |
| `try_run` | `(&Exp<T>) -> Result<T, CycleError>` | Non-panicking `run`, catches cycles |
| `map` | `(Exp<T>, Fn(T) -> U) -> Exp<U>` | Apply function to expression result |
| `cell` | `(Exp<T>) -> Exp<Cell<T>>` | Create new reactive cell |
| `cell_with` | `(T) -> Cell<T>` | Convenience: create cell with constant |
| `cell_from` | `(Exp<T>) -> Cell<T>` | Convenience: create cell from expression* |
| `get` | `(Cell<T>) -> Exp<T>` | Read cell (lazy eval + caching + dependency tracking) |
| `set` | `(Cell<T>, Exp<T>)` | Update cell expression, triggers invalidation cascade |
| `watch` | `(&Cell<T>, Fn(&T)) -> WatchHandle<T>` | Register callback on re-evaluation* |
| `peek` | `(&Cell<T>) -> Option<T>` | Read cached value without dependency* |
| `batch` | `(FnOnce() -> R) -> R` | Defer invalidation across multiple sets* |
| `get2` | `(Cell<T>, Cell<U>) -> Exp<(T, U)>` | Read two cells as tuple |
| `get3` | `(Cell<T>, Cell<U>, Cell<V>) -> Exp<(T, U, V)>` | Read three cells as tuple |
| `map2` | `(Cell<T>, Cell<U>, Fn(T, U) -> V) -> Exp<V>` | Read two cells, apply function |
| `map3` | `(Cell<T>, Cell<U>, Cell<V>, Fn(T, U, V) -> W) -> Exp<W>` | Read three cells, apply function |
| `get4` | `(Cell<T>, Cell<U>, Cell<V>, Cell<W>) -> Exp<(T, U, V, W)>` | Read four cells as tuple* |
| `map4` | `(Cell<T>, ..., Cell<W>, Fn(T, U, V, W) -> X) -> Exp<X>` | Read four cells, apply function* |
| `fold_cells` | `(&[Cell<T>], A, Fn(A, T) -> A) -> Exp<A>` | Reduce cell slice with accumulator* |
| `map_cells!` | `(c1, ..., cN, \|v1, ..., vN\| body)` | Variadic cell map macro* |

\* = Extension beyond Neel Krishnaswami's original model.

### Change Propagation

`set(c, exp)` triggers an invalidation cascade: clears cached value, removes self from dependencies' observer lists, recursively invalidates all observers. On next `get`, cells lazily re-evaluate and re-register observers.

Diamond dependency patterns (e.g., `d` depends on `b` and `c`, both depend on `a`) are deduplicated: the `INVALIDATING` thread-local set ensures each cell is invalidated at most once per `set` call.

## Critical Implementation Detail: Borrow Management

The most common source of bugs in this codebase is `RefCell` borrow panics during recursive operations. **Always drop borrows before any operation that might transitively access the same cell:**

```rust
// CORRECT: Drop borrow before recursion
let code = cell.inner.borrow().code.clone();
// borrow is dropped here (temporary)
let (value, deps) = code.run_inner();  // May access other cells

// WRONG: Holding borrow during recursion → panic
let inner = cell.inner.borrow();
inner.code.run_inner();  // Panics if this re-enters the same cell
```

The `invalidate()` method uses `std::mem::take` to extract observers/reads, then `drop(inner)` before recursing.

## Key Rust-Specific Constraints

- **`T: Clone + 'static`** on all cell/expression APIs — `Clone` because `Fn` closures can be called multiple times; `'static` because closures are stored indefinitely.
- **Extensive `.clone()` in user code** — cells captured by multiple closures must be cloned explicitly (see tests for patterns).
- **Weak refs for observers** — breaks reference cycles that Rc can't handle (OCaml's GC handles this automatically).
- **`AtomicUsize` for cell IDs** — global counter, thread-safe by convention though the implementation is single-threaded (`Rc<RefCell<...>>` is not `Send`/`Sync`).
- **Cycle detection via `EVALUATING` thread-local** — `EvalGuard` RAII tracks cells mid-evaluation; entering a cell already in the set triggers a panic (`"Cycle detected: ..."`). Use `try_run` to convert this to `Result<T, CycleError>`.
- **Invalidation deduplication via `INVALIDATING` thread-local** — prevents redundant invalidation in diamond dependency graphs; cleared at start and end of each `set` call.
- **`BATCH_QUEUE` thread-local** — defers invalidation inside `batch()` calls; outermost batch flushes with INVALIDATING dedup.
