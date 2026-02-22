use spreadsheet::*;
#[allow(unused_imports)]
use std::cell::Cell as StdCell;
#[allow(unused_imports)]
use std::rc::Rc;

fn main() {
    divan::main();
}

#[divan::bench]
fn bench_cell_create(bencher: divan::Bencher) {
    bencher.bench_local(|| cell_with(0i32));
}

#[divan::bench]
fn bench_single_get(bencher: divan::Bencher) {
    let a = cell_with(42i32);
    bencher.bench_local(|| run(&get(a.clone())));
}

#[divan::bench]
fn bench_set_then_get(bencher: divan::Bencher) {
    let a = cell_with(0i32);
    let b = run(&cell(bind(get(a.clone()), |v| return_(v + 1))));
    // Initial evaluation
    let _ = run(&get(b.clone()));
    bencher.bench_local(|| {
        set(a.clone(), return_(1));
        run(&get(b.clone()))
    });
}

#[divan::bench(args = [1, 5, 10, 50])]
fn bench_chain_propagation(bencher: divan::Bencher, n: usize) {
    let root = cell_with(0i32);
    let mut current = root.clone();
    for _ in 0..n {
        let prev = current.clone();
        current = run(&cell(bind(get(prev), |v| return_(v + 1))));
    }
    let leaf = current;
    // Initial evaluation to populate the chain
    let _ = run(&get(leaf.clone()));
    bencher.bench_local(|| {
        set(root.clone(), return_(1));
        run(&get(leaf.clone()))
    });
}

#[divan::bench(args = [1, 5, 10, 50])]
fn bench_fan_out(bencher: divan::Bencher, n: usize) {
    let root = cell_with(0i32);
    let leaves: Vec<_> = (0..n)
        .map(|i| {
            let r = root.clone();
            run(&cell(bind(get(r), move |v| return_(v + i as i32))))
        })
        .collect();
    // Initial evaluation
    for leaf in &leaves {
        let _ = run(&get(leaf.clone()));
    }
    bencher.bench_local(|| {
        set(root.clone(), return_(1));
        for leaf in &leaves {
            run(&get(leaf.clone()));
        }
    });
}

#[divan::bench]
fn bench_diamond(bencher: divan::Bencher) {
    let a = cell_with(0i32);
    let b = run(&cell(bind(get(a.clone()), |v| return_(v + 1))));
    let c = run(&cell(bind(get(a.clone()), |v| return_(v + 2))));
    let b2 = b.clone();
    let c2 = c.clone();
    let d = run(&cell(bind(get(b2), move |bv| {
        bind(get(c2.clone()), move |cv| return_(bv + cv))
    })));
    let _ = run(&get(d.clone()));
    bencher.bench_local(|| {
        set(a.clone(), return_(1));
        run(&get(d.clone()))
    });
}

#[divan::bench]
fn bench_batch_fan_in(bencher: divan::Bencher) {
    let a = cell_with(0i32);
    let b = cell_with(0i32);
    let c = cell_with(0i32);
    let a2 = a.clone();
    let b2 = b.clone();
    let c2 = c.clone();
    let sum = run(&cell(map3(a2, b2, c2, |x, y, z| x + y + z)));
    let _ = run(&get(sum.clone()));
    bencher.bench_local(|| {
        batch(|| {
            set(a.clone(), return_(1));
            set(b.clone(), return_(2));
            set(c.clone(), return_(3));
        });
        run(&get(sum.clone()))
    });
}

#[divan::bench]
fn bench_watch(bencher: divan::Bencher) {
    let a = cell_with(0i32);
    let count = Rc::new(StdCell::new(0u64));
    let count2 = count.clone();
    watch(&a, move |_| {
        count2.set(count2.get() + 1);
    });
    // Initial evaluation
    let _ = run(&get(a.clone()));
    bencher.bench_local(|| {
        set(a.clone(), return_(1));
        run(&get(a.clone()))
    });
}

#[divan::bench(args = [3, 10, 50])]
fn bench_fold_cells(bencher: divan::Bencher, n: usize) {
    let cells: Vec<_> = (0..n).map(|i| cell_with(i as i32)).collect();
    let sum = run(&cell(fold_cells(&cells, 0, |acc, v| acc + v)));
    let _ = run(&get(sum.clone()));
    bencher.bench_local(|| {
        set(cells[0].clone(), return_(99));
        run(&get(sum.clone()))
    });
}
