use glam::{FloatExt, Mat4, Quat, Vec3};
use stardust_xr_asteroids::{
    Context, CustomElement as _, Element, Entity, Migrate, Reify, Tasker,
    client::ClientState,
    components::{Containable, Derezzable, Lines},
    elements::{Pen, PenState, Spatial},
};
use stardust_xr_fusion::{
    drawable::{Line, LinePoint},
    fields::{CubicBezierControlPoint, Shape},
    types::{Posef, rgba_linear},
};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    stardust_xr_asteroids::client::run::<State>(&[])
        .await
        .unwrap();
}
const SPACING: f32 = 0.004;
const SWEEPS: usize = 60;
/// m/s where a point gets the full pull toward its chord, slower strokes keep their detail
const REFERENCE_SPEED: f32 = 0.3;
/// resampled points per spline anchor, the field is a linear scan so every anchor costs on each sample
const SPLINE_STRIDE: usize = 6;

#[derive(Clone, Copy, Debug)]
struct StrokePoint {
    pos: Vec3,
    thickness: f32,
    t: f32,
}

/// the whole stroke is rebuilt from the raw samples every frame, so the tip settles as you keep drawing
fn stabilize(raw: &[StrokePoint]) -> Vec<LinePoint> {
    let mut points = resample(raw, SPACING);
    // weights come from the unsmoothed points so relaxing can't feed back into them
    let weights: Vec<(f32, f32)> = points
        .windows(3)
        .map(|w| {
            let before = w[0].pos.distance(w[1].pos);
            let total = before + w[1].pos.distance(w[2].pos);
            let t = if total > 0.0 { before / total } else { 0.5 };
            let dt = w[2].t - w[0].t;
            let pull = if dt > 0.0 {
                (total / dt / REFERENCE_SPEED).min(1.0)
            } else {
                1.0
            };
            (t, pull)
        })
        .collect();
    for _ in 0..SWEEPS {
        for (i, &(t, pull)) in weights.iter().enumerate() {
            let target = points[i].pos.lerp(points[i + 2].pos, t);
            points[i + 1].pos = points[i + 1].pos.lerp(target, pull);
        }
    }
    points
        .into_iter()
        .map(|p| LinePoint {
            point: p.pos.into(),
            thickness: p.thickness,
            color: rgba_linear!(1.0, 0.0, 0.0, 1.0),
        })
        .collect()
}

/// even arc length spacing so the smoothing pulls the same amount no matter how fast you draw
fn resample(raw: &[StrokePoint], spacing: f32) -> Vec<StrokePoint> {
    let Some(&first) = raw.first() else {
        return Vec::new();
    };
    let mut out = vec![first];
    let mut residual = 0.0;
    for w in raw.windows(2) {
        let (a, b) = (w[0], w[1]);
        let seg = a.pos.distance(b.pos);
        if seg < 1e-5 {
            continue;
        }
        let mut d = spacing - residual;
        while d <= seg {
            let t = d / seg;
            out.push(StrokePoint {
                pos: a.pos.lerp(b.pos, t),
                thickness: a.thickness.lerp(b.thickness, t),
                t: a.t.lerp(b.t, t),
            });
            d += spacing;
        }
        residual = seg - (d - spacing);
    }
    let tip = raw[raw.len() - 1];
    if out[out.len() - 1].pos.distance(tip.pos) > 1e-5 {
        out.push(tip);
    }
    out
}

/// catmull-rom through every few points, the stroke is already smooth so a sparse fit loses nothing you can grab
fn spline(line: &Line) -> Vec<CubicBezierControlPoint> {
    let pts = &line.points;
    let mut idx: Vec<usize> = (0..pts.len()).step_by(SPLINE_STRIDE).collect();
    if pts.len() > 1 && idx.last() != Some(&(pts.len() - 1)) {
        idx.push(pts.len() - 1);
    }
    let anchor = |i: usize| Vec3::from(pts[idx[i]].point);
    (0..idx.len())
        .map(|i| {
            let p = anchor(i);
            let tangent = (anchor((i + 1).min(idx.len() - 1)) - anchor(i.saturating_sub(1))) / 6.0;
            CubicBezierControlPoint {
                handle_in: (p - tangent).into(),
                anchor: p.into(),
                handle_out: (p + tangent).into(),
                thickness: pts[idx[i]].thickness,
            }
        })
        .collect()
}

#[derive(serde::Serialize, serde::Deserialize, Debug)]
struct State {
    strokes: Vec<Line>,
    line_thickness: f32,
    pen_pose: Option<Posef>,
    #[serde(skip)]
    raw: Vec<StrokePoint>,
}
impl Default for State {
    fn default() -> Self {
        State {
            strokes: Vec::new(),
            line_thickness: 0.005,
            pen_pose: Some(Posef::default()),
            raw: Vec::new(),
        }
    }
}
impl State {
    fn check_dead(&self, context: &Context) {
        if self.pen_pose.is_none() && self.strokes.is_empty() {
            context.stop();
        }
    }
}
impl Migrate for State {
    type Old = State;
}
impl ClientState for State {
    const APP_ID: &'static str = "org.stardustxr.Comet";
}
impl Reify for State {
    fn reify(
        &self,
        context: &Context,
        _tasks: impl Tasker<Self>,
        _props: (),
    ) -> impl Element<Self> {
        Spatial::default()
            .build()
            .maybe_child(self.pen_pose.map(|pen_pose| {
                Entity::new(Shape::Transform {
                    transform: (Mat4::from_rotation_translation(
                        Quat::from(pen_pose.orientation),
                        Vec3::from(pen_pose.position),
                    ) * Mat4::from_translation([0.0, 0.075 / 2.0, 0.0].into()))
                    .into(),
                    shape: Box::new(Shape::Cylinder {
                        length: 0.075,
                        radius: 0.0025,
                    }),
                })
                .component(Containable::default())
                .component(Derezzable::new({
                    let context = context.clone();
                    move |state: &mut State| {
                        println!("die pen, die");
                        state.pen_pose.take();
                        state.check_dead(&context);
                    }
                }))
                .build()
                .child(
                    Pen::<State>::new(pen_pose.position, pen_pose.orientation, {
                        let context = context.clone();
                        move |state, pen_state, pos, rot| {
                            let Some(pen_pose) = state.pen_pose.as_mut() else {
                                return;
                            };
                            pen_pose.position = pos;
                            pen_pose.orientation = rot;
                            match pen_state {
                                PenState::StartedDrawing(strength) => {
                                    state.raw = vec![StrokePoint {
                                        pos: pen_pose.position.into(),
                                        thickness: state.line_thickness * strength,
                                        t: context.time(),
                                    }];
                                    state.strokes.push(Line {
                                        points: stabilize(&state.raw),
                                        cyclic: false,
                                    });
                                }
                                PenState::Drawing(_) if state.raw.is_empty() => {}
                                PenState::Drawing(strength) => {
                                    state.raw.push(StrokePoint {
                                        pos: pen_pose.position.into(),
                                        thickness: state.line_thickness * strength,
                                        t: context.time(),
                                    });
                                    if let Some(stroke) = state.strokes.last_mut() {
                                        stroke.points = stabilize(&state.raw);
                                    }
                                }
                                PenState::StoppedDrawing => state.raw.clear(),
                                _ => {}
                            };
                        }
                    })
                    .color(rgba_linear!(0.5, 0.0, 0.0, 1.0))
                    .hand_draw_threshold(0.65_f32)
                    .build(),
                )
            }))
            .children(self.strokes.iter().enumerate().map(|(i, line)| {
                Entity::new(Shape::CubicBezierSpline {
                    points: spline(line),
                    cyclic: false,
                })
                .component(Derezzable::new({
                    let context = context.clone();
                    move |state: &mut State| {
                        println!("die stroke, die");
                        // derezzing the stroke being drawn ends it, otherwise drawing would continue into the one before
                        if i == state.strokes.len() - 1 {
                            state.raw.clear();
                        }
                        state.strokes.remove(i);
                        state.check_dead(&context);
                    }
                }))
                .component(Lines::new(vec![line.clone()]))
                .build()
            }))
    }
}
