// ── BVH ──────────────────────────────────────────────────────────────────────

use super::types::{BvhNode, TriangleBvh};

const BVH_LEAF_SIZE: usize = 8;

#[derive(Clone)]
struct BvhTri {
    aabb_min: [f32; 3],
    aabb_max: [f32; 3],
    centroid: [f32; 3],
    tri_index: u32,
}

#[derive(Default)]
struct BvhBuild {
    nodes: Vec<BvhNode>,
    tri_indices: Vec<u32>,
}

pub(super) fn build_bvh(vertices: &[[f32; 3]], triangles: &[[u32; 3]]) -> TriangleBvh {
    if triangles.is_empty() {
        return TriangleBvh {
            nodes: Vec::new(),
            tri_indices: Vec::new(),
        };
    }

    let items: Vec<BvhTri> = triangles
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let a = vertices[t[0] as usize];
            let b = vertices[t[1] as usize];
            let c = vertices[t[2] as usize];
            let aabb_min = [
                a[0].min(b[0]).min(c[0]),
                a[1].min(b[1]).min(c[1]),
                a[2].min(b[2]).min(c[2]),
            ];
            let aabb_max = [
                a[0].max(b[0]).max(c[0]),
                a[1].max(b[1]).max(c[1]),
                a[2].max(b[2]).max(c[2]),
            ];
            let centroid = [
                (aabb_min[0] + aabb_max[0]) * 0.5,
                (aabb_min[1] + aabb_max[1]) * 0.5,
                (aabb_min[2] + aabb_max[2]) * 0.5,
            ];
            BvhTri {
                aabb_min,
                aabb_max,
                centroid,
                tri_index: i as u32,
            }
        })
        .collect();

    let mut build = BvhBuild::default();
    let mut items_mut = items;
    bvh_recurse(&mut build, &mut items_mut);

    TriangleBvh {
        nodes: build.nodes,
        tri_indices: build.tri_indices,
    }
}

fn bvh_recurse(build: &mut BvhBuild, items: &mut [BvhTri]) -> i32 {
    // Aggregate AABB.
    let mut aabb_min = [f32::INFINITY; 3];
    let mut aabb_max = [f32::NEG_INFINITY; 3];
    for it in items.iter() {
        for ax in 0..3 {
            if it.aabb_min[ax] < aabb_min[ax] {
                aabb_min[ax] = it.aabb_min[ax];
            }
            if it.aabb_max[ax] > aabb_max[ax] {
                aabb_max[ax] = it.aabb_max[ax];
            }
        }
    }

    let node_idx = build.nodes.len();
    build.nodes.push(BvhNode {
        aabb_min,
        aabb_max,
        left: 0,
        right: 0,
    });

    if items.len() <= BVH_LEAF_SIZE {
        // Leaf: record the triangle index range in tri_indices.
        let start = build.tri_indices.len() as i32;
        for it in items.iter() {
            build.tri_indices.push(it.tri_index);
        }
        let end = build.tri_indices.len() as i32;
        // Mark as leaf with !start and !end (bitwise NOT, easy to detect).
        build.nodes[node_idx].left = !start;
        build.nodes[node_idx].right = !end;
        return node_idx as i32;
    }

    // Median-split on the longest axis.
    let extent = [
        aabb_max[0] - aabb_min[0],
        aabb_max[1] - aabb_min[1],
        aabb_max[2] - aabb_min[2],
    ];
    let axis = if extent[0] >= extent[1] && extent[0] >= extent[2] {
        0
    } else if extent[1] >= extent[2] {
        1
    } else {
        2
    };
    let mid = items.len() / 2;
    items.select_nth_unstable_by(mid, |a, b| {
        a.centroid[axis]
            .partial_cmp(&b.centroid[axis])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let (left_items, right_items) = items.split_at_mut(mid);

    let left_idx = bvh_recurse(build, left_items);
    let right_idx = bvh_recurse(build, right_items);
    build.nodes[node_idx].left = left_idx;
    build.nodes[node_idx].right = right_idx;
    node_idx as i32
}
