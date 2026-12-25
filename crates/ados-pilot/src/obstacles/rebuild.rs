//! The grid made anew round the vehicle, and the same without what moves.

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

impl Obstacles {
    /// Rebuild the grid around `center` from tiles and the current scan.
    pub fn rebuild(&mut self, center: V2, now_ms: u64) {
        let movers: Vec<_> = self
            .movers
            .list(now_ms)
            .chain(self.movers.beside().map(|a| &a.m))
            .map(|m| body(m, now_ms))
            .collect();
        self.moving = !movers.is_empty();
        self.grid.reset(center);
        if self.moving {
            self.still.reset(center);
        }
        if let Some(off) = self.offset {
            let res = self.tile_res_m;
            let span = res * self.tile_cells as f32;
            for (&(ix, iy), tile) in &self.tiles {
                let origin = [ix as f32 * span + off[0], iy as f32 * span + off[1]];
                if !self.grid.overlaps(origin, span) {
                    continue;
                }
                for (lx, ly) in tile.occupied() {
                    let ne = [
                        origin[0] + (lx as f32 + 0.5) * res,
                        origin[1] + (ly as f32 + 0.5) * res,
                    ];
                    mark(&mut self.grid, &mut self.still, &movers, ne);
                }
            }
        }
        if self.scan_fresh(now_ms) {
            let walls = self.hits.iter().map(|h| h.ne);
            for ne in walls.chain(self.world_cells.iter().copied()) {
                mark(&mut self.grid, &mut self.still, &movers, ne);
            }
        }
        // `center` is the vehicle: each mover's sweep leaves it room.
        self.movers.mark(&mut self.grid, center, now_ms);
        self.grid.transform();
        if self.moving {
            self.still.transform();
        }
    }

    /// The grid as last rebuilt without what moves: no mover's sweep, and
    /// nothing seen where a mover is. Only what stands still proves that no
    /// way leads somewhere, and only that is worth remembering.
    pub fn still(&self) -> &Grid {
        if self.moving {
            &self.still
        } else {
            &self.grid
        }
    }
}
