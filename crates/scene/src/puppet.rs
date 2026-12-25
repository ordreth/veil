//! Puppets: a mesh whose vertices follow bones, and the animations that move
//! them. How layers of animation add up is a guess, checked by eye.

use std::f32::consts::{PI, TAU};
use std::rc::Rc;

use crate::scene::{compose, Affine, Mesh, UNMOVED};

#[derive(Debug)]
pub struct Bone {
    /// Comes before this bone.
    pub parent: Option<usize>,
    /// Where it was, within its parent, when the mesh was drawn.
    pub bind: Affine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Loop,
    /// There and back again.
    Mirror,
    Single,
}

/// A bone within its parent: position, turns about x, y and z, and scale.
pub type Key = [f32; 9];

#[derive(Debug)]
pub struct Animation {
    pub id: u64,
    pub mode: Mode,
    /// Keys a second.
    pub fps: f32,
    /// Of each bone, its keys; never none.
    pub tracks: Vec<Vec<Key>>,
}

/// A named point on a bone, where other objects hang.
#[derive(Debug)]
pub struct Attachment {
    pub name: String,
    pub bone: usize,
    pub local: Affine,
}

#[derive(Debug)]
pub struct Puppet {
    pub mesh: Mesh,
    /// Of each vertex, the bones that move it and how much; empty without bones.
    pub weights: Vec<[(usize, f32); 4]>,
    pub bones: Vec<Bone>,
    pub animations: Vec<Animation>,
    pub attachments: Vec<Attachment>,
    /// The file also reshapes the mesh, which is not done.
    pub morphs: bool,
}

/// One of the animations a scene plays on a puppet.
#[derive(Debug)]
pub struct Playing {
    /// Its index in the puppet's.
    pub animation: usize,
    pub rate: f32,
    pub blend: f32,
    /// Adds how far it is from its first key; otherwise it replaces.
    pub additive: bool,
}

/// A puppet in motion.
#[derive(Debug)]
pub struct Rig {
    pub puppet: Rc<Puppet>,
    /// Applied in this order.
    pub layers: Vec<Playing>,
}

/// Where each bone is in the mesh's space, with each at `local` within its parent.
fn chain(bones: &[Bone], local: impl Fn(usize, &Bone) -> Affine) -> Vec<Affine> {
    let mut world: Vec<Affine> = Vec::with_capacity(bones.len());
    for (index, bone) in bones.iter().enumerate() {
        let own = local(index, bone);
        let parent = bone.parent.and_then(|p| world.get(p));
        world.push(parent.map_or(own, |&p| compose(p, own)));
    }
    world
}

/// `None` for what squashes everything flat.
pub(crate) fn invert([a, b, c, d, x, y]: Affine) -> Option<Affine> {
    let det = a * d - b * c;
    let [a, b, c, d] = [d / det, -b / det, -c / det, a / det];
    (det != 0.0 && det.is_finite()).then(|| [a, b, c, d, -(a * x + c * y), -(b * x + d * y)])
}

impl Puppet {
    /// Where the bones were when the mesh was drawn.
    pub fn rest(&self) -> Vec<Affine> {
        chain(&self.bones, |_, bone| bone.bind)
    }
}

fn key([a, b, c, d, x, y]: Affine) -> Key {
    let sx = a.hypot(b);
    let sy = if sx > 0.0 { (a * d - b * c) / sx } else { 0.0 };
    [x, y, 0.0, 0.0, 0.0, b.atan2(a), sx, sy, 1.0]
}

/// The mesh is flat, so a turn about x or y only foreshortens it.
fn affine([x, y, _, ax, ay, az, sx, sy, _]: Key) -> Affine {
    let ((sa, ca), (sb, cb), (sc, cc)) = (ax.sin_cos(), ay.sin_cos(), az.sin_cos());
    [
        cb * cc * sx,
        cb * sc * sx,
        (cc * sb * sa - sc * ca) * sy,
        (sc * sb * sa + cc * ca) * sy,
        x,
        y,
    ]
}

/// The key `seconds` into a track, between the two nearest.
fn sample(track: &[Key], mode: Mode, fps: f32, seconds: f32) -> Key {
    let last = track.len().saturating_sub(1);
    let end = last as f32;
    let mut at = (seconds * fps).max(0.0);
    if !at.is_finite() || last == 0 {
        at = 0.0;
    } else {
        at = match mode {
            Mode::Loop => at % end,
            Mode::Mirror => end - (at % (2.0 * end) - end).abs(),
            Mode::Single => at.min(end),
        };
    }
    let from = (at as usize).min(last);
    let part = at - from as f32;
    let to = track[(from + 1).min(last)];
    let mut out = track[from];
    for (index, (value, next)) in out.iter_mut().zip(to).enumerate() {
        *value += difference(index, *value, next) * part;
    }
    out
}

/// From `from` to `to`; an angle goes the short way round.
fn difference(index: usize, from: f32, to: f32) -> f32 {
    let step = to - from;
    if (3..6).contains(&index) {
        (step + PI).rem_euclid(TAU) - PI
    } else {
        step
    }
}

impl Rig {
    /// What each bone does to the vertices on it, `seconds` after the start.
    pub fn pose(&self, seconds: f32) -> Vec<Affine> {
        let puppet = &self.puppet;
        let world = chain(&puppet.bones, |index, bone| {
            let mut pose = key(bone.bind);
            let mut moved = false;
            for layer in &self.layers {
                let Some(animation) = puppet.animations.get(layer.animation) else {
                    continue;
                };
                let Some(track) = animation.tracks.get(index) else {
                    continue;
                };
                let Some(&first) = track.first() else {
                    continue;
                };
                let at = sample(track, animation.mode, animation.fps, seconds * layer.rate);
                let from = if layer.additive { first } else { pose };
                for (i, value) in pose.iter_mut().enumerate() {
                    *value += difference(i, from[i], at[i]) * layer.blend;
                }
                moved = true;
            }
            if moved {
                affine(pose)
            } else {
                bone.bind
            }
        });
        world
            .into_iter()
            .zip(puppet.rest())
            .map(|(now, rest)| invert(rest).map_or(UNMOVED, |back| compose(now, back)))
            .collect()
    }

    /// The mesh's vertices under `pose`.
    pub fn skin(&self, pose: &[Affine]) -> Vec<[f32; 4]> {
        let mut vertices = self.puppet.mesh.vertices.clone();
        for (vertex, weights) in vertices.iter_mut().zip(&self.puppet.weights) {
            let [x, y, u, v] = *vertex;
            let (mut to_x, mut to_y, mut total) = (0.0, 0.0, 0.0);
            for &(bone, weight) in weights {
                let Some(&[a, b, c, d, dx, dy]) = pose.get(bone) else {
                    continue;
                };
                to_x += weight * (a * x + c * y + dx);
                to_y += weight * (b * x + d * y + dy);
                total += weight;
            }
            if total > 0.0 {
                *vertex = [to_x / total, to_y / total, u, v];
            }
        }
        vertices
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(x: &[f32]) -> Vec<Key> {
        let at = |&x| [x, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0];
        x.iter().map(at).collect()
    }

    #[test]
    fn keys_are_sampled_by_the_mode() {
        let track = track(&[0.0, 10.0, 20.0]);
        let at = |mode, seconds| sample(&track, mode, 1.0, seconds)[0];
        assert_eq!(at(Mode::Single, 5.0), 20.0);
        assert_eq!(at(Mode::Loop, 2.5), 5.0);
        assert_eq!(at(Mode::Mirror, 3.0), 10.0);
        assert_eq!(at(Mode::Mirror, 4.5), 5.0);
    }

    #[test]
    fn an_angle_goes_the_short_way_round() {
        assert!(difference(5, 3.0, -3.0) > 0.0);
        assert_eq!(difference(0, 3.0, -3.0), -6.0);
    }

    #[test]
    fn a_flat_transform_has_no_inverse() {
        assert_eq!(invert([0.0, 0.0, 0.0, 1.0, 1.0, 1.0]), None);
        assert_eq!(
            invert([2.0, 0.0, 0.0, 4.0, 2.0, 4.0]),
            Some([0.5, 0.0, 0.0, 0.25, -1.0, -1.0])
        );
    }
}
