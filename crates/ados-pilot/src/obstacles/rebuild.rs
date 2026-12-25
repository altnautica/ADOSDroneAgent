//! The grid made anew round the vehicle, and the same without what moves.

use std::sync::Arc;

use ados_protocol::pilot::MoverKind;

use super::{Grid, Mover, Obstacles};
use crate::geo::{self, V2};

/// What a mover's body and its trail in the map reach from its centre, m: a
/// person's (or one of unknown kind), and a road vehicle's. Its uncertainty
/// comes on top.
const PERSON_BODY_M: f32 = 0.75;
const VEHICLE_BODY_M: f32 = 2.5;
/// Another aircraft's, and the most its uncertainty adds: a silent one may
/// be metres from where it was heard, and the walls there still stand.
const AIRCRAFT_BODY_M: f32 = 1.0;
const AIRCRAFT_SIGMA_MAX_M: f32 = 1.0;

/// Where a mover is at `now_ms`, and how far from there it may be seen.
fn body(m: &Mover, now_ms: u64) -> (V2, f32) {
    let sigma = m.sigma_at(now_ms);
    let r = match m.kind {
        MoverKind::Person | MoverKind::Unknown => PERSON_BODY_M + sigma,
        MoverKind::Vehicle => VEHICLE_BODY_M + sigma,
        MoverKind::Aircraft => AIRCRAFT_BODY_M + sigma.min(AIRCRAFT_SIGMA_MAX_M),
    };
    (m.at(now_ms), r)
}

/// Mark `ne` in `grid`, and in `still` unless one of the `movers` is there.
fn mark(grid: &mut Grid, still: &mut Grid, movers: &[(V2, f32)], ne: V2) {
    grid.mark(ne);
    if !movers.is_empty() && movers.iter().all(|&(at, r)| geo::dist(ne, at) > r) {
        still.mark(ne);
    }
}

/// The grid in `slot`, to be made anew: a plan in the making keeps the one
/// it holds, and this one takes a new block (nothing is copied: a reset
/// overwrites every cell).
fn own(slot: &mut Arc<Grid>) -> &mut Grid {
    if Arc::get_mut(slot).is_none() {
        *slot = Arc::default();
    }
    Arc::make_mut(slot)
}

impl Obstacles {
    /// Changes when what is held no longer lies where it was shown: the map
    /// jumped against the vehicle by more than [`super::MOVED_M`], its cells changed
    /// size, the FC's estimate stepped, or another sensor became the source.
    /// A plan made on an earlier one is no plan now.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The obstacle source is a 3D map (or a planar scan).
    pub(super) fn source_is_map(&mut self, map: bool) {
        if self.scan_ms.is_some() && self.map_source != map {
            self.epoch += 1;
        }
        self.map_source = map;
    }

    /// The grid, for a test to draw in.
    #[cfg(test)]
    pub fn grid_mut(&mut self) -> &mut Grid {
        Arc::make_mut(&mut self.grid)
    }

    /// Rebuild the grid around `center` from tiles and the current scan.
    pub fn rebuild(&mut self, center: V2, now_ms: u64) {
        let movers: Vec<_> = self
            .movers
            .list(now_ms)
            .chain(self.movers.beside().map(|a| &a.m))
            .map(|m| body(m, now_ms))
            .collect();
        self.moving = !movers.is_empty();
        let fresh = self.scan_fresh(now_ms);
        let (grid, still) = (own(&mut self.grid), own(&mut self.still));
        grid.reset(center);
        if self.moving {
            still.reset(center);
        }
        if let Some(off) = self.offset {
            let res = self.tile_res_m;
            let span = res * self.tile_cells as f32;
            for (&(ix, iy), tile) in &self.tiles {
                let origin = [ix as f32 * span + off[0], iy as f32 * span + off[1]];
                if !grid.overlaps(origin, span) {
                    continue;
                }
                for (lx, ly) in tile.occupied() {
                    let ne = [
                        origin[0] + (lx as f32 + 0.5) * res,
                        origin[1] + (ly as f32 + 0.5) * res,
                    ];
                    mark(grid, still, &movers, ne);
                }
            }
        }
        if fresh {
            let walls = self.hits.iter().map(|h| h.ne);
            for ne in walls.chain(self.world_cells.iter().copied()) {
                mark(grid, still, &movers, ne);
            }
        }
        // `center` is the vehicle: each mover's sweep leaves it room.
        self.movers.mark(grid, center, now_ms);
        grid.transform();
        if self.moving {
            still.transform();
        }
    }

    /// The grid as last rebuilt without what moves: no mover's sweep, and
    /// nothing seen where a mover is. Only what stands still proves that no
    /// way leads somewhere, and only that is worth remembering.
    pub fn still(&self) -> &Arc<Grid> {
        if self.moving {
            &self.still
        } else {
            &self.grid
        }
    }
}
