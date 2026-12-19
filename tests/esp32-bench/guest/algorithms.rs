//! The same as in `bench.lua`. Compiled to WebAssembly, and also natively as a reference.

use core::{fmt::Write, ptr::addr_of_mut};

#[inline(never)]
pub fn fib(n: i32) -> i32 {
    if n < 2 {
        n
    } else {
        fib(n - 1) + fib(n - 2)
    }
}

pub fn integers(n: i32) -> i32 {
    let mut x = 1i32;
    let mut sum = 0i32;
    for i in 1..=n {
        x = x.wrapping_mul(1103515245).wrapping_add(12345);
        sum = (sum ^ (x >> 16)).wrapping_add(i);
    }
    sum
}

/// Mandelbrot set
pub fn floats(n: i32) -> i32 {
    let mut inside = 0;
    for py in 0..n {
        let y0 = py as f32 / n as f32 * 2.0 - 1.0;
        for px in 0..n {
            let x0 = px as f32 / n as f32 * 3.0 - 2.0;
            let (mut x, mut y, mut i) = (0.0f32, 0.0f32, 0);
            while i < 50 && x * x + y * y <= 4.0 {
                let t = x * x - y * y + x0;
                y = 2.0 * x * y + y0;
                x = t;
                i += 1;
            }
            if i == 50 {
                inside += 1;
            }
        }
    }
    inside
}

#[derive(Copy, Clone)]
struct Object {
    x: i32,
    y: i32,
    vx: i32,
    vy: i32,
    active: bool,
}

pub fn objects(n: i32) -> i32 {
    const EMPTY: Object = Object {
        x: 0,
        y: 0,
        vx: 0,
        vy: 0,
        active: false,
    };
    static mut OBJECTS: [Object; 300] = [EMPTY; 300];
    let objects = unsafe { &mut *addr_of_mut!(OBJECTS) };
    for (o, i) in objects.iter_mut().zip(1..) {
        *o = Object {
            x: i,
            y: 0,
            vx: i % 7 - 3,
            vy: i % 5 - 2,
            active: i % 3 != 0,
        };
    }
    for _ in 0..n {
        for o in objects.iter_mut() {
            if o.active {
                o.x += o.vx;
                o.y += o.vy;
            }
        }
    }
    objects.iter().fold(0, |sum, o| (sum ^ o.x) + o.y)
}

const SIZE: usize = 5000;

pub fn sieve(n: i32) -> i32 {
    static mut FLAGS: [bool; SIZE + 1] = [false; SIZE + 1];
    let flags = unsafe { &mut *addr_of_mut!(FLAGS) };
    let mut count = 0;
    for _ in 0..n {
        count = 0;
        flags.fill(true);
        for i in 2..=SIZE {
            if flags[i] {
                count += 1;
                for j in (i * 2..=SIZE).step_by(i) {
                    flags[j] = false;
                }
            }
        }
    }
    count
}

pub fn heapsort(n: i32) -> i32 {
    static mut VALUES: [i32; 1001] = [0; 1001];
    let a = unsafe { &mut *addr_of_mut!(VALUES) };
    let n = n as usize;
    let mut x = 1i32;
    for i in 1..=n {
        x = x.wrapping_mul(1103515245).wrapping_add(12345);
        a[i] = x >> 16;
    }
    fn sift(a: &mut [i32; 1001], mut root: usize, last: usize) {
        let value = a[root];
        while root * 2 <= last {
            let mut child = root * 2;
            if child < last && a[child] < a[child + 1] {
                child += 1;
            }
            if a[child] <= value {
                break;
            }
            a[root] = a[child];
            root = child;
        }
        a[root] = value;
    }
    for i in (1..=n / 2).rev() {
        sift(a, i, n);
    }
    for last in (2..=n).rev() {
        a.swap(1, last);
        sift(a, 1, last - 1);
    }
    for i in 2..=n {
        if a[i - 1] > a[i] {
            return -1;
        }
    }
    a[n / 2]
}

/// Converts numbers to strings
pub fn strings(n: i32) -> i32 {
    struct Buffer([u8; 24], usize);
    impl Write for Buffer {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let end = self.1 + s.len();
            self.0[self.1..end].copy_from_slice(s.as_bytes());
            self.1 = end;
            Ok(())
        }
    }
    let mut sum = 0;
    for i in 1..=n {
        let mut s = Buffer([0; 24], 0);
        let _ = write!(s, "item {i}");
        sum += s.1 as i32 + s.0[s.1 - 1] as i32;
    }
    sum
}

pub fn host_calls(n: i32, host_add: impl Fn(i32, i32) -> i32) -> i32 {
    let mut sum = 0;
    for i in 1..=n {
        sum = host_add(sum, i);
    }
    sum
}
