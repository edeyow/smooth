//! One silhouette behind all the islands. Only its blurred outside reaches the screen.
use super::*;
use crate::play::Carrier;

pub struct BarShadow {
    pub visual: SpriteVisual,
    mask: ContainerVisual,
    surface: CompositionVisualSurface,
    members: Vec<ContainerVisual>,
    screen: Vector2,
    bottom: bool,
    height: f32,
    shrink: Option<(Instant, f32)>,
}

impl BarShadow {
    pub fn new(c: &Compositor, screen: (f32, f32), scale: f32) -> Result<Self> {
        let screen = Vector2 { X: screen.0, Y: screen.1 };
        let mask = c.CreateContainerVisual()?;
        mask.SetSize(screen)?;
        let surface = c.CreateVisualSurface()?;
        surface.SetSourceVisual(&mask)?;
        let input = CompositionEffectSourceParameter::Create(h!("silhouette"))?;
        let effect = Effect::outer_shadow(input.cast()?, 10.0 * scale)?;
        let brush = c.CreateEffectFactory(&effect)?.CreateBrush()?;
        brush.SetSourceParameter(h!("silhouette"), &c.CreateSurfaceBrushWithSurface(&surface)?)?;
        let visual = c.CreateSpriteVisual()?;
        visual.SetBrush(&brush)?;
        Ok(Self { visual, mask, surface, members: vec![], screen, bottom: false, height: 0.0, shrink: None })
    }

    // Keep the blur confined to a narrow strip except when a panel grows out of it.
    fn crop(&mut self, height: f32) -> Result<()> {
        let y = if self.bottom { self.screen.Y - height } else { 0.0 };
        let size = Vector2 { X: self.screen.X, Y: height };
        self.surface.SetSourceOffset(Vector2 { X: 0.0, Y: y })?;
        self.surface.SetSourceSize(size)?;
        self.visual.SetOffset(Vector3 { X: 0.0, Y: y, Z: 0.0 })?;
        self.visual.SetSize(size)?;
        self.height = height;
        Ok(())
    }

    pub fn tick(&mut self, now: Instant) -> Option<Instant> {
        let (at, height) = self.shrink?;
        if now < at {
            return Some(at);
        }
        self.shrink = None;
        let _ = self.crop(height);
        None
    }

    pub fn update(&mut self, islands: &[(&Glass, &Carrier)], pill_height: f32, margin: f32, bottom: bool, strength: f32) -> Result<()> {
        self.visual.SetOpacity(0.20 * strength)?;
        let tallest = islands.iter().map(|(g, _)| g.target().rect.h).fold(pill_height, f32::max);
        // Allow room for the spring to overshoot. Keep the larger surface during collapse.
        let height = (margin + tallest * 1.15 + pill_height).ceil().min(self.screen.Y);
        let flipped = self.bottom != bottom;
        self.bottom = bottom;
        if flipped || height >= self.height {
            self.shrink = None;
            if flipped || height > self.height {
                self.crop(height)?;
            }
        } else if self.shrink.is_none_or(|(_, h)| h != height) {
            self.shrink = Some((Instant::now() + Duration::from_secs(1), height));
        }
        if !flipped && self.members.iter().eq(islands.iter().map(|(_, carrier)| &carrier.visual)) {
            return Ok(());
        }
        let c = self.visual.Compositor()?;
        let children = self.mask.Children()?;
        children.RemoveAll()?;
        self.members.clear();
        let black = c.CreateColorBrushWithColor(ui_color(Color::BLACK))?;
        for (glass, carrier) in islands {
            glass.shadow.SetIsVisible(false)?;
            // Reuse the live geometry, including the changing radius of an opening panel.
            let body = c.CreateSpriteVisual()?;
            body.SetSize(self.screen)?;
            body.SetBrush(&black)?;
            body.SetClip(&c.CreateGeometricClipWithGeometry(&glass.outline)?)?;
            let outer = c.CreateContainerVisual()?;
            outer.Children()?.InsertAtTop(&body)?;
            for (dest, src) in [(body.cast::<Visual>()?, &glass.root), (outer.cast()?, &carrier.visual)] {
                for property in ["CenterPoint", "Scale", "Offset", "Opacity"] {
                    let expr = c.CreateExpressionAnimationWithExpression(&HSTRING::from(format!("v.{property}")))?;
                    expr.SetReferenceParameter(h!("v"), src)?;
                    dest.StartAnimation(&HSTRING::from(property), &expr)?;
                }
            }
            children.InsertAtTop(&outer)?;
            self.members.push(carrier.visual.clone());
        }
        if islands.len() < 2 {
            return Ok(());
        }
        // Span all animated bounds, including while the islands are being reordered.
        let bind = |formula: String| -> Result<ExpressionAnimation> {
            let expr = c.CreateExpressionAnimationWithExpression(&HSTRING::from(formula))?;
            for (i, (g, carrier)) in islands.iter().enumerate() {
                expr.SetReferenceParameter(&HSTRING::from(format!("g{i}")), &g.props)?;
                expr.SetReferenceParameter(&HSTRING::from(format!("c{i}")), &carrier.visual)?;
            }
            Ok(expr)
        };
        let extent = |op: &str, term: fn(usize) -> String| (0..islands.len()).map(term).reduce(|a, b| format!("{op}({a}, {b})")).unwrap();
        let left = extent("Min", |i| format!("g{i}.px - g{i}.w * g{i}.ax"));
        let right = extent("Max", |i| format!("g{i}.px + g{i}.w * (1 - g{i}.ax)"));
        let visible = extent("Min", |i| format!("c{i}.Opacity"));
        let y = if bottom { self.screen.Y - margin - pill_height } else { margin };
        let pill = c.CreateRoundedRectangleGeometry()?;
        pill.SetCornerRadius(Vector2 { X: pill_height / 2.0, Y: pill_height / 2.0 })?;
        pill.StartAnimation(h!("Offset"), &bind(format!("Vector2({left}, {y})"))?)?;
        pill.StartAnimation(h!("Size"), &bind(format!("Vector2(({right}) - ({left}), {pill_height})"))?)?;
        let bridge = c.CreateSpriteVisual()?;
        bridge.SetSize(self.screen)?;
        bridge.SetBrush(&black)?;
        bridge.SetClip(&c.CreateGeometricClipWithGeometry(&pill)?)?;
        bridge.StartAnimation(h!("Opacity"), &bind(visible)?)?;
        children.InsertAtBottom(&bridge)
    }
}
