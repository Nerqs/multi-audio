//! Pequenos blocos de DSP: filtros biquad (equalizador) e limitador suave.

use std::f64::consts::PI;

/// Filtro biquad (Transposed Direct Form II), fórmulas do "Audio EQ Cookbook" (RBJ).
#[derive(Clone, Copy)]
pub struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
    bypass: bool,
}

impl Default for Biquad {
    fn default() -> Self {
        Self { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0, z1: 0.0, z2: 0.0, bypass: true }
    }
}

pub enum EqKind {
    LowShelf,
    Peak,
    HighShelf,
}

impl Biquad {
    /// Recalcula os coeficientes mantendo o estado interno (sem estalos).
    pub fn set(&mut self, kind: &EqKind, fs: f64, f0: f64, gain_db: f64) {
        if gain_db.abs() < 0.05 {
            self.bypass = true;
            return;
        }
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * f0 / fs;
        let (sn, cs) = w0.sin_cos();
        let (b0, b1, b2, a0, a1, a2);
        match kind {
            EqKind::LowShelf | EqKind::HighShelf => {
                // inclinação S = 1
                let alpha = sn / 2.0 * 2f64.sqrt();
                let k = 2.0 * a.sqrt() * alpha;
                if matches!(kind, EqKind::LowShelf) {
                    b0 = a * ((a + 1.0) - (a - 1.0) * cs + k);
                    b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cs);
                    b2 = a * ((a + 1.0) - (a - 1.0) * cs - k);
                    a0 = (a + 1.0) + (a - 1.0) * cs + k;
                    a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cs);
                    a2 = (a + 1.0) + (a - 1.0) * cs - k;
                } else {
                    b0 = a * ((a + 1.0) + (a - 1.0) * cs + k);
                    b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cs);
                    b2 = a * ((a + 1.0) + (a - 1.0) * cs - k);
                    a0 = (a + 1.0) - (a - 1.0) * cs + k;
                    a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cs);
                    a2 = (a + 1.0) - (a - 1.0) * cs - k;
                }
            }
            EqKind::Peak => {
                let q = 0.7;
                let alpha = sn / (2.0 * q);
                b0 = 1.0 + alpha * a;
                b1 = -2.0 * cs;
                b2 = 1.0 - alpha * a;
                a0 = 1.0 + alpha / a;
                a1 = -2.0 * cs;
                a2 = 1.0 - alpha / a;
            }
        }
        if self.bypass {
            self.z1 = 0.0;
            self.z2 = 0.0;
        }
        self.b0 = b0 / a0;
        self.b1 = b1 / a0;
        self.b2 = b2 / a0;
        self.a1 = a1 / a0;
        self.a2 = a2 / a0;
        self.bypass = false;
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        if self.bypass {
            return x;
        }
        let x = x as f64;
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y as f32
    }
}

/// Limitador suave: linear até 0.8, depois comprime até no máximo 1.0.
#[inline]
pub fn soft_clip(x: f32) -> f32 {
    let ax = x.abs();
    if ax <= 0.8 {
        x
    } else {
        x.signum() * (0.8 + 0.2 * ((ax - 0.8) / 0.2).tanh())
    }
}
