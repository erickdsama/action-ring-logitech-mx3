//! Geometría e interacción del anillo, sin nada de Wayland. Unidades lógicas.

use std::{f64::consts::TAU, time::Duration};

/// Lado del cuadrado que ocupa el anillo.
pub const SIZE: i32 = 320;
/// Distancia del centro a cada burbuja.
pub const ORBIT: f64 = 112.0;
/// Radio sin selección alrededor del centro.
const DEAD_ZONE: f64 = 36.0;
/// Con el anillo fijo, más allá de esto se considera "fuera".
const OUTER: f64 = 175.0;
/// Movimiento mínimo para distinguir un arrastre de un clic.
const DRAG: f64 = 10.0;
/// Un clic más corto que esto deja el anillo abierto.
const TAP: Duration = Duration::from_millis(300);

type Point = (f64, f64);

/// Posición de la burbuja `i` respecto al centro; 0 arriba, sentido horario.
pub fn bubble(i: usize, count: usize) -> Point {
    let angle = TAU * i as f64 / count as f64;
    (ORBIT * angle.sin(), -ORBIT * angle.cos())
}

fn sector((dx, dy): Point, count: usize) -> usize {
    let turns = dx.atan2(-dy).rem_euclid(TAU) / TAU;
    (turns * count as f64).round() as usize % count
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    Close,
    Run(usize),
}

#[derive(Debug)]
pub struct Ring {
    pub center: Point,
    pub selected: Option<usize>,
    start: Point,
    count: usize,
    dragged: bool,
    sticky: bool,
}

impl Ring {
    /// Abre el anillo en el cursor, sin salirse de una pantalla de `screen`.
    pub fn new(cursor: Point, screen: (u32, u32), count: usize, sticky: bool) -> Self {
        let half = f64::from(SIZE) / 2.0;
        let fit = |v: f64, len: u32| v.min(f64::from(len) - half).max(half).round();
        Ring {
            center: (fit(cursor.0, screen.0), fit(cursor.1, screen.1)),
            selected: None,
            start: cursor,
            count,
            dragged: false,
            sticky,
        }
    }

    /// Esquina superior izquierda del cuadrado del anillo.
    pub fn corner(&self) -> (i32, i32) {
        (
            self.center.0 as i32 - SIZE / 2,
            self.center.1 as i32 - SIZE / 2,
        )
    }

    /// Actualiza la selección; devuelve `true` si cambió.
    pub fn motion(&mut self, p: Point) -> bool {
        self.dragged |= (p.0 - self.start.0).hypot(p.1 - self.start.1) > DRAG;
        let d = (p.0 - self.center.0, p.1 - self.center.1);
        let distance = d.0.hypot(d.1);
        let hit = self.dragged && distance > DEAD_ZONE && !(self.sticky && distance > OUTER);
        let selected = hit.then(|| sector(d, self.count));
        std::mem::replace(&mut self.selected, selected) != selected
    }

    /// Se soltó el botón del mouse que abrió el anillo.
    pub fn release(&mut self, held: Duration) -> Outcome {
        if self.sticky {
            Outcome::Stay
        } else if !self.dragged && held < TAP {
            self.sticky = true;
            Outcome::Stay
        } else {
            self.confirm()
        }
    }

    pub fn confirm(&self) -> Outcome {
        self.selected.map_or(Outcome::Close, Outcome::Run)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: (u32, u32) = (2259, 1271);
    const LONG: Duration = Duration::from_secs(1);
    const SHORT: Duration = Duration::from_millis(100);

    #[test]
    fn every_bubble_selects_itself() {
        for count in 2..=12 {
            for i in 0..count {
                let mut ring = Ring::new((800.0, 600.0), SCREEN, count, false);
                let (x, y) = bubble(i, count);
                assert!(ring.motion((800.0 + x, 600.0 + y)));
                assert_eq!(ring.release(LONG), Outcome::Run(i), "{i} de {count}");
            }
        }
    }

    #[test]
    fn quick_flick_runs() {
        let mut ring = Ring::new((800.0, 600.0), SCREEN, 8, false);
        ring.motion((1400.0, 600.0));
        assert_eq!(ring.release(SHORT), Outcome::Run(2));
    }

    #[test]
    fn tap_keeps_open_then_click_chooses_or_cancels() {
        let mut ring = Ring::new((800.0, 600.0), SCREEN, 8, false);
        ring.motion((802.0, 601.0));
        assert_eq!(ring.release(SHORT), Outcome::Stay);
        ring.motion((800.0, 500.0));
        assert_eq!(ring.confirm(), Outcome::Run(0));
        ring.motion((800.0, 200.0));
        assert_eq!(ring.confirm(), Outcome::Close);
    }

    #[test]
    fn holding_still_or_returning_to_center_cancels() {
        let mut ring = Ring::new((800.0, 600.0), SCREEN, 8, false);
        assert_eq!(ring.release(LONG), Outcome::Close);
        let mut ring = Ring::new((800.0, 600.0), SCREEN, 8, false);
        ring.motion((900.0, 600.0));
        ring.motion((800.0, 600.0));
        assert_eq!(ring.release(LONG), Outcome::Close);
    }

    #[test]
    fn corner_stays_on_screen_without_accidental_selection() {
        let mut ring = Ring::new((2258.0, 0.0), SCREEN, 8, false);
        assert_eq!(ring.corner(), (2259 - SIZE, 0));
        ring.motion((2257.0, 1.0));
        assert_eq!(ring.selected, None);
        assert_eq!(ring.release(SHORT), Outcome::Stay);
    }
}
