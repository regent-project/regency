//! The path of a ribbon on the graph (D31), from its cluster's outline to
//! its assignment's card: straight, or through the points the user dragged
//! it to ([`through`]).

use crate::canvas::link_end;

pub type Point = (f64, f64);

/// Segments of a drawn curve.
const STEPS: usize = 16;
/// Segments between two points of a spline.
const SPLINE_STEPS: usize = 8;
fn sub(a: Point, b: Point) -> Point {
    (a.0 - b.0, a.1 - b.1)
}

fn norm(a: Point) -> f64 {
    a.0.hypot(a.1)
}

fn mix(a: Point, b: Point, t: f64) -> Point {
    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
}

/// The point of segment `a`→`b` nearest to `p`: how far along (0 to 1), and
/// its distance to `p`.
fn nearest(a: Point, b: Point, p: Point) -> (f64, f64) {
    let (v, w) = (sub(b, a), sub(p, a));
    let t = ((w.0 * v.0 + w.1 * v.1) / (v.0 * v.0 + v.1 * v.1).max(1e-9)).clamp(0.0, 1.0);
    (t, norm(sub(p, mix(a, b, t))))
}

fn outline(cluster: Point, radius: f64, towards: Point) -> Point {
    let v = sub(towards, cluster);
    let len = norm(v).max(1e-9);
    (
        cluster.0 + v.0 / len * radius,
        cluster.1 + v.1 / len * radius,
    )
}

fn straight(cluster: Point, radius: f64, card: Point) -> Vec<Point> {
    let start = outline(cluster, radius, card);
    vec![start, link_end(start.0, start.1, card.0, card.1)]
}

/// The curve going through the points `via`, from the cluster to the card.
pub fn through(cluster: Point, radius: f64, card: Point, via: &[Point]) -> Vec<Point> {
    let (Some(first), Some(last)) = (via.first(), via.last()) else {
        return straight(cluster, radius, card);
    };
    if via.len() == 1 {
        return bow(cluster, radius, card, *first);
    }
    let mut points = vec![outline(cluster, radius, *first)];
    points.extend_from_slice(via);
    points.push(link_end(last.0, last.1, card.0, card.1));
    spline(&points)
}

/// A smooth curve through `points` (centripetal Catmull-Rom: no loop nor
/// overshoot, however uneven the points).
fn spline(points: &[Point]) -> Vec<Point> {
    let n = points.len();
    let mirrored = |a: Point, b: Point| (2.0 * a.0 - b.0, 2.0 * a.1 - b.1);
    let mut p = vec![mirrored(points[0], points[1])];
    p.extend_from_slice(points);
    p.push(mirrored(points[n - 1], points[n - 2]));
    let mut path = vec![points[0]];
    for q in p.windows(4) {
        let mut t = [0.0; 4];
        for i in 1..4 {
            t[i] = t[i - 1] + norm(sub(q[i], q[i - 1])).sqrt().max(1e-3);
        }
        for step in 1..=SPLINE_STEPS {
            let at = t[1] + (t[2] - t[1]) * step as f64 / SPLINE_STEPS as f64;
            let between =
                |a: Point, b: Point, i: usize, j: usize| mix(a, b, (at - t[i]) / (t[j] - t[i]));
            let (a, b, c) = (
                between(q[0], q[1], 0, 1),
                between(q[1], q[2], 1, 2),
                between(q[2], q[3], 2, 3),
            );
            path.push(between(between(a, b, 0, 2), between(b, c, 1, 3), 1, 2));
        }
    }
    path
}

fn bow(cluster: Point, radius: f64, card: Point, via: Point) -> Vec<Point> {
    let a = outline(cluster, radius, via);
    let b = link_end(via.0, via.1, card.0, card.1);
    // a quadratic curve at `via` after `t`: near an end, its control point
    // would be thrown far away
    let t = nearest(a, b, via).0.clamp(0.2, 0.8);
    let control = |a: f64, b: f64, via: f64| {
        (via - (1.0 - t).powi(2) * a - t * t * b) / (2.0 * t * (1.0 - t))
    };
    let c = (control(a.0, b.0, via.0), control(a.1, b.1, via.1));
    (0..=STEPS)
        .map(|i| {
            let s = i as f64 / STEPS as f64;
            mix(mix(a, c, s), mix(c, b, s), s)
        })
        .collect()
}

/// The distance from `p` to `path`.
pub fn distance(path: &[Point], p: Point) -> f64 {
    path.windows(2)
        .map(|s| nearest(s[0], s[1], p).1)
        .fold(f64::MAX, f64::min)
}

pub fn length(path: &[Point]) -> f64 {
    path.windows(2).map(|s| norm(sub(s[1], s[0]))).sum()
}

/// `path` from `skip` map units after its start.
pub fn after(path: &[Point], skip: f64) -> Vec<Point> {
    let mut left = skip;
    for (i, s) in path.windows(2).enumerate() {
        let len = norm(sub(s[1], s[0]));
        if len > left {
            let mut rest = vec![mix(s[0], s[1], left / len)];
            rest.extend_from_slice(&path[i + 1..]);
            return rest;
        }
        left -= len;
    }
    path.last().copied().into_iter().collect()
}

/// How far along `path` its point nearest to `p` is, in map units.
pub fn position(path: &[Point], p: Point) -> f64 {
    let (mut before, mut best) = (0.0, (f64::MAX, 0.0));
    for s in path.windows(2) {
        let (t, d) = nearest(s[0], s[1], p);
        let len = norm(sub(s[1], s[0]));
        if d < best.0 {
            best = (d, before + t * len);
        }
        before += len;
    }
    best.1
}

pub fn middle(path: &[Point]) -> Option<Point> {
    after(path, length(path) / 2.0).first().copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLUSTER: Point = (0.0, 0.0);
    const CARD: Point = (1000.0, 0.0);

    #[test]
    fn a_ribbon_is_straight_or_goes_through_its_point() {
        let path = through(CLUSTER, 50.0, CARD, &[]);
        assert_eq!((path.len(), path[0]), (2, (50.0, 0.0)));
        let via = (400.0, 300.0);
        assert!(distance(&through(CLUSTER, 50.0, CARD, &[via]), via) < 5.0);
    }

    #[test]
    fn a_ribbon_goes_through_all_its_points_in_order() {
        let via = [
            (250.0, 200.0),
            (500.0, -150.0),
            (520.0, -160.0),
            (800.0, 90.0),
        ];
        let path = through(CLUSTER, 50.0, CARD, &via);
        for p in via {
            assert!(distance(&path, p) < 1e-6);
        }
        let along: Vec<f64> = via.iter().map(|p| position(&path, *p)).collect();
        assert!(along.is_sorted(), "{along:?}");
        // no wild swing between two close points
        assert!(path.iter().all(|p| p.1.abs() < 230.0));
    }

    #[test]
    fn a_path_is_cut_along_its_length() {
        let path = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0)];
        assert_eq!(after(&path, 4.0)[0], (4.0, 0.0));
        assert_eq!(after(&path, 15.0), [(10.0, 5.0), (10.0, 10.0)]);
        assert_eq!(middle(&path), Some((10.0, 0.0)));
    }
}
