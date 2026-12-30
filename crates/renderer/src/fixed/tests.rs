use super::*;
use anyrender::recording::RenderCommand;
use rebook_layout::{LayoutViewport, RasterImage, RasterOrigin, fixed::Draw};
use rebook_publication::PublicationUrl;

fn plate(transform: Affine) -> PageDisplayList {
    let bounds = Rect::new(0., 0., 12., 12.);
    let image = RasterImage {
        deferred: None,
        origin: None,
        blob: None,
        width: 5,
        height: 8,
        pixels: Arc::from([255; 5 * 8 * 4]),
    };
    let draw = |transform, paint| Draw {
        offset: None,
        truncated: false,
        transform,
        clips: vec![(Affine::IDENTITY, bounds)],
        paint,
    };
    let paper = rebook_layout::ReaderStyle::default().background;
    DisplayListCompiler.compile(&PageLayout {
        viewport: LayoutViewport::new(12, 12).unwrap(),
        decorations: vec![],
        background: paper,
        leading_gap: 0.,
        items: vec![PageItem::Fixed(Canvas {
            bounds,
            original_width: bounds.width(),
            paragraphs: vec![],
            draws: vec![
                draw(Affine::IDENTITY, Paint::Fill(bounds, paper)),
                draw(
                    transform,
                    Paint::Image(image, Rect::new(0., 0., 5., 8.), true),
                ),
            ],
        })],
    })
}

fn recorded_image(scene: &anyrender::Scene) -> Affine {
    scene
        .commands
        .iter()
        .find_map(|cmd| match cmd {
            RenderCommand::Fill(fill) if matches!(fill.brush, anyrender::Paint::Image(_)) => {
                Some(fill.transform)
            }
            _ => None,
        })
        .expect("image draw")
}

#[test]
fn native_plate_snaps_only_at_paint_time_in_both_paths() {
    let page = plate(Affine::translate((3.5, 0.5)));
    let bounds = Rect::new(3.5, 0.5, 8.5, 8.5);
    assert_eq!(page.image_bounds(), Some(bounds));
    let mut scene = anyrender::Scene::new();
    page.paint_on_worker(
        &mut scene,
        Affine::IDENTITY,
        bounds,
        false,
        |_| unreachable!(),
    );
    assert_eq!(recorded_image(&scene), Affine::translate((4., 1.)));
    assert_eq!(page.image_bounds(), Some(bounds));

    // The second page's offset and the eventual DPI/scroll transform must
    // participate exactly once. The same pixel can be in a negative tile.
    let page = plate(Affine::translate((1.25, 0.25)) * Affine::scale(0.5));
    let device = Affine::translate((0.5, -3.)) * Affine::scale(2.);
    let mut desktop = anyrender::Scene::new();
    page.paint_image_layer_for_device(&mut desktop, 10.25, None, None, None, device);
    let mut mobile = anyrender::Scene::new();
    page.paint_on_worker(
        &mut mobile,
        device * Affine::translate((10.25, 0.)),
        Rect::new(0., 0., 12., 12.),
        false,
        |_| unreachable!(),
    );
    assert_eq!(
        device * recorded_image(&desktop),
        Affine::translate((24., -2.))
    );
    assert_eq!(device * recorded_image(&desktop), recorded_image(&mobile));
}

#[test]
fn keep_fractional_origins_for_scaled_rotated_and_composite_artwork() {
    let origin = Affine::translate((3.5, 1.5));
    let paint = |page: &PageDisplayList| {
        let mut scene = anyrender::Scene::new();
        page.paint_image_layer_in(&mut scene, 0., None);
        recorded_image(&scene)
    };
    for m in [
        Affine::scale(0.99),
        Affine::scale(2.),
        Affine::rotate(0.1),
        Affine::skew(0.1, 0.),
    ] {
        assert_eq!(paint(&plate(origin * m)), origin * m);
    }

    let mut page = plate(origin);
    page.commands.push(page.commands[1].clone());
    page.fixed.push(page.fixed[1].clone());
    assert_eq!(paint(&page), origin);

    let mut page = plate(origin);
    let DisplayCommand::Image(image) = &mut page.commands[1] else {
        unreachable!()
    };
    let mut preview = image.ready_data().unwrap();
    preview.width = 3;
    assert_eq!(
        align_native_image(image, &preview, origin, Affine::IDENTITY),
        origin
    );
    image.origin = Some(RasterOrigin {
        href: PublicationUrl::parse("plate.png").unwrap(),
        width: 10,
        height: 16,
    });
    assert_eq!(paint(&page), origin);
}
