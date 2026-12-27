//! Where the graph's cards and clusters go by default (D31): the clusters
//! (the hosts) in the middle, the assignments in orbit around them, each
//! near the hosts it selects. Links are straight, so the order of the
//! assignments on the orbit and the places of the clusters are searched for
//! the fewest links passing over a cluster they do not concern, then
//! crossing each other. Deterministic: the same fleet gives the same map.

pub type Point = (f64, f64);

/// A cluster of hosts: its radius and its assignments (their indices).
#[derive(Clone, PartialEq, Debug)]
pub struct Cluster {
    pub radius: f64,
    pub nodes: Vec<usize>,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Places {
    pub nodes: Vec<Point>,
    pub clusters: Vec<Point>,
}

/// Free space between two clusters, and around the cards.
const GAP: f64 = 60.0;
/// The map is wider than high, like screens.
const ASPECT: f64 = 1.5;
/// What a link passing over a foreign cluster and two links crossing cost,
/// against one more average link length.
const OVER: f64 = 3.0;
const CROSS: f64 = 1.0;
const ROUNDS: usize = 90;
/// Elementary steps the search may take: a big fleet gets fewer tries.
const BUDGET: usize = 12_000_000;

fn norm(a: Point) -> f64 {
    a.0.hypot(a.1)
}

fn sub(a: Point, b: Point) -> Point {
    (a.0 - b.0, a.1 - b.1)
}

struct Search<'a> {
    clusters: &'a [Cluster],
    count: usize,
    card_radius: f64,
    /// An assignment of every host says nothing of where a cluster belongs:
    /// the fewer clusters an assignment has, the more it attracts them.
    pull: Vec<f64>,
    /// Half axes of the ellipse holding the clusters.
    inner: Point,
}

impl Search<'_> {
    /// The assignments on the orbit, `order[i]` being in slot `i`, `size`
    /// times the inner ellipse.
    fn orbit(&self, order: &[usize], size: f64) -> Vec<Point> {
        let mut out = vec![(0.0, 0.0); self.count];
        for (slot, node) in order.iter().enumerate() {
            let a = -std::f64::consts::FRAC_PI_2
                + slot as f64 / self.count as f64 * std::f64::consts::TAU;
            out[*node] = (
                a.cos() * (self.inner.0 * size + self.card_radius),
                a.sin() * (self.inner.1 * size + self.card_radius),
            );
        }
        out
    }

    /// Each cluster towards its assignments, then apart from each other.
    fn settle(&self, nodes: &[Point]) -> Vec<Point> {
        let targets: Vec<Point> = self
            .clusters
            .iter()
            .enumerate()
            .map(|(k, c)| {
                let total: f64 = c.nodes.iter().map(|n| self.pull[*n]).sum();
                let sum = c.nodes.iter().fold((0.0, 0.0), |s, n| {
                    (
                        s.0 + nodes[*n].0 * self.pull[*n],
                        s.1 + nodes[*n].1 * self.pull[*n],
                    )
                });
                // a little apart from the clusters with the same target
                let a = k as f64 * 2.399;
                (
                    sum.0 / total.max(1e-9) * 0.8 + a.cos(),
                    sum.1 / total.max(1e-9) * 0.8 + a.sin(),
                )
            })
            .collect();
        let mut at = targets.clone();
        for round in 0..ROUNDS {
            let pull = if round < ROUNDS * 2 / 3 { 0.06 } else { 0.0 };
            for (p, t) in at.iter_mut().zip(&targets) {
                p.0 += (t.0 - p.0) * pull;
                p.1 += (t.1 - p.1) * pull;
            }
            self.spread(&mut at);
        }
        at
    }

    fn spread(&self, at: &mut [Point]) {
        for i in 0..at.len() {
            for j in i + 1..at.len() {
                let v = sub(at[j], at[i]);
                let min = self.clusters[i].radius + self.clusters[j].radius + GAP;
                if v.0.abs() >= min || v.1.abs() >= min {
                    continue;
                }
                let d = norm(v);
                if d >= min {
                    continue;
                }
                let u = if d < 1e-6 {
                    let a = (i * 7 + j * 13) as f64;
                    (a.cos(), a.sin())
                } else {
                    (v.0 / d, v.1 / d)
                };
                let push = (min - d) / 2.0;
                at[i] = (at[i].0 - u.0 * push, at[i].1 - u.1 * push);
                at[j] = (at[j].0 + u.0 * push, at[j].1 + u.1 * push);
            }
        }
    }

    /// The smallest orbit clear of the clusters, in the same order.
    fn enclose(&self, order: &[usize], clusters: &[Point]) -> Vec<Point> {
        let mut size = 0.4;
        loop {
            let nodes = self.orbit(order, size);
            let clear = nodes.iter().all(|n| {
                clusters
                    .iter()
                    .zip(self.clusters)
                    .all(|(p, c)| norm(sub(*p, *n)) >= c.radius + self.card_radius + GAP * 0.5)
            });
            let apart = (1..order.len())
                .all(|i| norm(sub(nodes[order[i - 1]], nodes[order[i]])) >= 2.0 * self.card_radius);
            if (clear && apart) || size > 20.0 {
                return nodes;
            }
            size += 0.05;
        }
    }

    fn cost(&self, nodes: &[Point], clusters: &[Point]) -> f64 {
        let links: Vec<(usize, usize, Point, Point)> = self
            .clusters
            .iter()
            .enumerate()
            .flat_map(|(k, c)| c.nodes.iter().map(move |n| (k, *n)))
            .map(|(k, n)| (k, n, clusters[k], nodes[n]))
            .collect();
        let mut cost = 0.0;
        for (i, (k, n, a, b)) in links.iter().enumerate() {
            let v = sub(*b, *a);
            let len2 = (v.0 * v.0 + v.1 * v.1).max(1e-9);
            cost += len2.sqrt() / (self.inner.0 + self.inner.1);
            for (other, (p, c)) in clusters.iter().zip(self.clusters).enumerate() {
                if other == *k {
                    continue;
                }
                let w = sub(*p, *a);
                let t = ((w.0 * v.0 + w.1 * v.1) / len2).clamp(0.0, 1.0);
                let d = norm((w.0 - v.0 * t, w.1 - v.1 * t));
                if d < c.radius {
                    cost += OVER * (0.4 + 0.6 * (1.0 - d / c.radius));
                }
            }
            for (k2, n2, c, d) in &links[i + 1..] {
                if k2 != k && n2 != n && crossing(*a, *b, *c, *d) {
                    cost += CROSS;
                }
            }
        }
        cost
    }
}

fn crossing(a: Point, b: Point, c: Point, d: Point) -> bool {
    let side =
        |a: Point, b: Point, p: Point| (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0) > 0.0;
    side(a, b, c) != side(a, b, d) && side(c, d, a) != side(c, d, b)
}

thread_local! {
    static LAST: std::cell::RefCell<Option<(usize, Vec<Cluster>, Places)>> =
        const { std::cell::RefCell::new(None) };
}

/// [`place`], or the places found last while they still fit: a cluster
/// growing or shrinking a little must not reorganise the whole map.
pub fn places(count: usize, clusters: &[Cluster], card_radius: f64) -> Places {
    LAST.with_borrow_mut(|last| {
        if let Some((known, before, places)) = last
            && *known == count
            && before.len() == clusters.len()
            && before.iter().zip(clusters).all(|(old, new)| {
                old.nodes == new.nodes
                    && new.radius <= old.radius + GAP / 3.0
                    && new.radius >= old.radius * 0.5
            })
        {
            return places.clone();
        }
        let found = place(count, clusters, card_radius);
        *last = Some((count, clusters.to_vec(), found.clone()));
        found
    })
}

/// Every cluster must have an assignment; `card_radius`: half the room a
/// card takes.
fn place(count: usize, clusters: &[Cluster], card_radius: f64) -> Places {
    if count == 0 {
        return Places::default();
    }
    let area: f64 = clusters
        .iter()
        .map(|c| (c.radius + GAP / 2.0).powi(2))
        .sum::<f64>()
        / 0.7;
    let mut degree = vec![0usize; count];
    for c in clusters {
        for n in &c.nodes {
            degree[*n] += 1;
        }
    }
    let search = Search {
        clusters,
        count,
        card_radius,
        pull: degree.iter().map(|d| 1.0 / (*d).max(1) as f64).collect(),
        inner: ((area * ASPECT).sqrt(), (area / ASPECT).sqrt()),
    };
    let links: usize = clusters.iter().map(|c| c.nodes.len()).sum();
    let (n, step) = (clusters.len(), links * links / 2 + links * clusters.len());
    let tries = |each: usize| BUDGET / 2 / each.max(1);

    let tried = |order: &[usize]| {
        let at = search.settle(&search.orbit(order, 1.0));
        let nodes = search.enclose(order, &at);
        let cost = search.cost(&nodes, &at);
        (cost, nodes, at)
    };
    let mut order: Vec<usize> = (0..count).collect();
    let mut best = tried(&order);
    // the assignments' order: swapped two by two while it helps
    let mut left = tries(ROUNDS * n * n / 2 + step);
    let mut better = true;
    while better && left > 0 {
        better = false;
        for i in 0..count {
            for j in i + 1..count {
                if left == 0 {
                    break;
                }
                left -= 1;
                order.swap(i, j);
                let now = tried(&order);
                if now.0 < best.0 - 1e-9 {
                    best = now;
                    better = true;
                } else {
                    order.swap(i, j);
                }
            }
        }
    }
    // then the clusters' places, the same way
    let mut left = tries(12 * n * n / 2 + step);
    let mut better = true;
    while better && left > 0 {
        better = false;
        for i in 0..n {
            for j in i + 1..n {
                if left == 0 {
                    break;
                }
                left -= 1;
                let mut at = best.2.clone();
                at.swap(i, j);
                for _ in 0..12 {
                    search.spread(&mut at);
                }
                let nodes = search.enclose(&order, &at);
                let cost = search.cost(&nodes, &at);
                if cost < best.0 - 1e-9 {
                    best = (cost, nodes, at);
                    better = true;
                }
            }
        }
    }
    let (_, nodes, clusters) = best;
    Places { nodes, clusters }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARD: f64 = 125.0;

    fn cluster(radius: f64, nodes: &[usize]) -> Cluster {
        Cluster {
            radius,
            nodes: nodes.to_vec(),
        }
    }

    /// One assignment for every host, three systems, four roles.
    fn fleet() -> Vec<Cluster> {
        (1..=3)
            .flat_map(|os| (4..=7).map(move |role| cluster(90.0, &[0, os, role])))
            .collect()
    }

    #[test]
    fn hosts_are_in_the_middle_and_assignments_around_them() {
        let clusters = fleet();
        let places = place(8, &clusters, CARD);
        let nearest_card = places
            .nodes
            .iter()
            .map(|p| norm(*p))
            .fold(f64::MAX, f64::min);
        let mean = places.clusters.iter().map(|p| norm(*p)).sum::<f64>() / 12.0;
        assert!(mean < nearest_card, "{mean} {nearest_card}");
        // nothing overlaps
        for (i, a) in places.clusters.iter().enumerate() {
            for n in &places.nodes {
                assert!(norm(sub(*a, *n)) >= 90.0 + CARD);
            }
            for b in &places.clusters[i + 1..] {
                assert!(norm(sub(*a, *b)) >= 180.0);
            }
        }
        for (i, a) in places.nodes.iter().enumerate() {
            for b in &places.nodes[i + 1..] {
                assert!(norm(sub(*a, *b)) >= 2.0 * CARD - 1e-6);
            }
        }
        assert!(place(8, &clusters, CARD) == places, "deterministic");
    }

    #[test]
    fn an_assignment_is_near_its_own_hosts() {
        let clusters = [
            cluster(60.0, &[0]),
            cluster(60.0, &[1]),
            cluster(60.0, &[2]),
            cluster(60.0, &[3]),
        ];
        let places = place(4, &clusters, CARD);
        for (k, c) in places.clusters.iter().enumerate() {
            let near = (0..4)
                .min_by(|a, b| {
                    norm(sub(places.nodes[*a], *c)).total_cmp(&norm(sub(places.nodes[*b], *c)))
                })
                .unwrap();
            assert_eq!(near, clusters[k].nodes[0]);
        }
    }

    #[test]
    fn a_few_more_hosts_move_nothing() {
        let mut clusters = fleet();
        let before = places(8, &clusters, CARD);
        clusters[3].radius += 13.0;
        assert!(places(8, &clusters, CARD) == before);
        clusters.push(cluster(60.0, &[0]));
        assert_eq!(places(8, &clusters, CARD).clusters.len(), 13);
    }

    #[test]
    fn nothing_to_place() {
        assert!(place(0, &[], CARD) == Places::default());
        assert_eq!(place(2, &[], CARD).nodes.len(), 2);
    }
}
