# Reactive Spreadsheet in Rust

![CI](https://github.com/FranklinChen/spreadsheet-rust/actions/workflows/ci.yml/badge.svg)

A Rust implementation of a reactive spreadsheet system using a monadic dataflow model, based on the architecture described in ["How to implement a spreadsheet"](https://semantic-domain.blogspot.com/2015/07/how-to-implement-spreadsheet.html).

This implementation faithfully mirrors the original OCaml implementation at [spreadsheet-ocaml](https://github.com/FranklinChen/spreadsheet-ocaml), adapted to Rust's ownership system and type constraints.

## Overview

The core idea is that cells are mutable containers holding expressions that can depend on other cells. Changes automatically propagate through the dependency graph via bidirectional tracking:

- **Cells** hold expressions and cache their computed values
- **Expressions** are monadic computations that track dependencies
- **Dependencies** are maintained bidirectionally (reads + observers)
- **Changes** propagate automatically through the invalidation cascade

## Architecture

### Core Types

- `Cell<T>`: A reactive cell containing a value of type T
- `Exp<T>`: A monadic expression that computes a value and tracks dependencies
- `ECell`/`WeakECell`: Type-erased cells for heterogeneous collections

### Memory Management

This implementation solves several Rust-specific challenges:

1. **Reference Cycles**: Uses `Weak` references in observers list to prevent memory leaks
   - Dependencies (`reads`) use strong `Rc` references
   - Reverse dependencies (`observers`) use `Weak` references
   - This breaks the cycle while maintaining the bidirectional graph

2. **Interior Mutability**: Uses `Rc<RefCell<...>>` for shared ownership with mutation
   - Careful borrow management to avoid runtime panics
   - Strategic `drop()` calls to release borrows before recursive operations

3. **Reusable Expressions**: Uses `Fn` closures instead of `FnOnce`
   - Expressions must be re-evaluable after invalidation
   - Requires `Clone` bounds on many types
   - More cloning than OCaml version due to closure constraints

4. **Type Erasure**: Trait objects (`dyn CellTrait`) for heterogeneous dependencies
   - Enables cells of different types to depend on each other
   - Single dependency graph despite heterogeneous cell types

## API

### Monadic Operations

```rust
// Pure value with no dependencies
return_<T>(value: T) -> Exp<T>

// Sequence expressions (monadic bind)
bind<T, U>(exp: Exp<T>, f: impl Fn(T) -> Exp<U>) -> Exp<U>

// Execute expression
run<T>(exp: &Exp<T>) -> T
```

### Cell Operations

```rust
// Create cell with initial expression
cell<T>(exp: Exp<T>) -> Exp<Cell<T>>

// Read cell value (with dependency tracking)
get<T>(cell: Cell<T>) -> Exp<T>

// Update cell expression (triggers invalidation cascade)
set<T>(cell: Cell<T>, exp: Exp<T>)
```

## Example

```rust
use spreadsheet::*;

// Create cells: a=1, b=2, c=a+b
let three_cells = bind(cell(return_(1)), |a| {
    bind(cell(return_(2)), move |b| {
        let a_clone = a.clone();
        let b_clone = b.clone();
        bind(
            cell(bind(get(a_clone.clone()), move |a_val| {
                bind(get(b_clone.clone()), move |b_val| {
                    return_(a_val + b_val)
                })
            })),
            move |c| return_((a.clone(), b.clone(), c)),
        )
    })
});

let (a, b, c) = run(&three_cells);

// c = 1 + 2 = 3
assert_eq!(run(&get(c.clone())), 3);

// Update a = 100, c automatically recomputes to 102
set(a.clone(), return_(100));
assert_eq!(run(&get(c.clone())), 102);
```

## Differences from OCaml Implementation

### Type System

- **Clone bounds**: Rust requires `T: Clone` for cells due to `Fn` closures
- **Explicit lifetimes**: `'static` bounds on expression closures
- **No implicit conversions**: Explicit type conversions (e.g., `as i32`)

### Memory Management

- **Weak references**: Observers use `Weak` to prevent cycles (automatic in OCaml GC)
- **RefCell panics**: Runtime borrow checking requires careful borrow management
- **Explicit drops**: Strategic `drop()` calls to release borrows
- **More cloning**: `Fn` closures require cloneable captures

### Error Handling

- **Stack overflow**: Fatal error in Rust (aborts process), catchable in OCaml
- **RefCell panics**: Runtime panics for borrow violations (compile-time in OCaml)

### Syntax

- **Explicit cloning**: Many `.clone()` calls for `Fn` closure captures
- **Type annotations**: More explicit type parameters in generic functions
- **Borrow checker**: Must satisfy Rust's ownership rules throughout

## Building and Testing

```bash
# Check code without building
cargo check

# Run tests
cargo test

# Run tests with output
cargo test -- --nocapture

# Run ignored tests (e.g., cycle test that aborts)
cargo test -- --ignored

# Format code
cargo fmt

# Run linter
cargo clippy

# Build release version
cargo build --release
```

## Performance

Benchmarks run via `cargo bench` (using [divan](https://github.com/nvzqz/divan)):

| Benchmark | Time |
|-----------|------|
| Cell create | ~41 ns |
| Single get (cached) | ~47 ns |
| Set + get (1 dep) | ~225 ns |
| Watch (set + get with callback) | ~145 ns |
| Chain propagation (50 cells) | ~7.9 µs |
| Fan-out (50 leaves) | ~8.5 µs |
| Diamond dependency | ~683 ns |

Key optimizations:
- **Zero-clone dependency registration**: `get()` moves the dependency list into the cell instead of cloning it, eliminating N `Rc` increments per evaluation
- **Single type-erasure**: `to_ecell()` is computed once per `get()` call and reused

## Comparison with Other Implementations

- [OCaml](https://github.com/FranklinChen/spreadsheet-ocaml) (reference implementation)
- [Scala](https://github.com/FranklinChen/spreadsheet-scala)
- [Haskell](https://github.com/FranklinChen/spreadsheet-haskell)
- [Ruby](https://github.com/FranklinChen/spreadsheet-ruby)

## Possible Future Directions

### API Extensions

- `zip_cells` — combine a slice of cells into an `Exp<Vec<T>>` (complement to `fold_cells`)
- `filter_cells` — like `fold_cells` but selectively include values
- `switch` — reactive conditional that takes a `Cell<bool>` and two expressions
- `getN!`/`mapN!` macro to generalize tuple helpers beyond 4
- `Cell::set` method for ergonomic `cell.set(exp)` instead of `set(cell, exp)`

### Performance

- Topological-order re-evaluation instead of lazy pull (avoids redundant evaluations in deep diamonds)
- `SmallVec` for `reads`/`observers` to reduce heap allocations for common small dependency counts

### Testing and Quality

- Miri run to check for undefined behavior
- More property tests covering `fold_cells`, `map_cells!`, `batch` + `fold_cells` interaction
- Stress tests with large cell graphs (hundreds/thousands of cells)

### Packaging

- Publish to crates.io
- Add `#![doc = include_str!("../README.md")]` for docs.rs
- CI badge in README

## References

- ["How to implement a spreadsheet"](https://semantic-domain.blogspot.com/2015/07/how-to-implement-spreadsheet.html) - Original blog post explaining the architecture
- [OCaml implementation](https://github.com/FranklinChen/spreadsheet-ocaml) - Reference implementation this port is based on

## License

This project follows the same license as the original OCaml implementation.
