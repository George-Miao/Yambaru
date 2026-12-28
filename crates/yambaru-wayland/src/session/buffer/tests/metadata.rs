use wayland_client::WEnum;
use wayland_client::protocol::wl_output;
use wayland_protocols::wp::color_management::v1::client::wp_color_manager_v1::{
    self as manager, Primaries, RenderIntent, TransferFunction as Transfer,
};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_output_v1 as head, wp_color_management_surface_feedback_v1 as feedback,
    wp_color_management_surface_v1 as managed, wp_image_description_creator_params_v1 as params,
    wp_image_description_info_v1 as info, wp_image_description_v1 as image,
};
use wayland_protocols::wp::color_representation::v1::client::wp_color_representation_manager_v1 as representation;
use wayland_protocols::wp::color_representation::v1::client::wp_color_representation_surface_v1::{
    self as represented, AlphaMode, Coefficients, Range,
};
use yambaru_color::{Alpha, Target as Destination};
use yambaru_render::Format;

use super::*;

type Management = manager::WpColorManagerV1;
type Representation = representation::WpColorRepresentationManagerV1;
type Image = image::WpImageDescriptionV1;
type Information = info::WpImageDescriptionInfoV1;
type Head = head::WpColorManagementOutputV1;
type Preference = feedback::WpColorManagementSurfaceFeedbackV1;

#[derive(Default)]
pub(super) struct Wire {
    pub manager: Option<Management>,
    pub representation: Option<Representation>,
    output: Option<wl_output::WlOutput>,
    shm: Vec<wl_shm::Format>,
    management: Vec<manager::Event>,
    representations: Vec<representation::Event>,
    ready: Vec<(u32, u32)>,
    failed: Vec<(u32, image::Cause)>,
    info: Vec<info::Event>,
    events: Vec<Change>,
}

#[derive(Debug, PartialEq)]
enum Change {
    Description,
    Done,
    Preferred(u32),
}

impl Wire {
    pub fn bind(
        &mut self,
        registry: &wl_registry::WlRegistry,
        name: u32,
        interface: &str,
        qh: &QueueHandle<Client>,
    ) {
        match interface {
            "wp_color_manager_v1" => self.manager = Some(registry.bind(name, 1, qh, ())),
            "wp_color_representation_manager_v1" => {
                self.representation = Some(registry.bind(name, 1, qh, ()))
            }
            "wl_output" if self.output.is_none() => {
                self.output = Some(registry.bind(name, 3, qh, ()))
            }
            _ => (),
        }
    }

    fn management(&self) -> &Management {
        self.manager.as_ref().unwrap()
    }

    fn representation(&self) -> &Representation {
        self.representation.as_ref().unwrap()
    }

    fn identity(&self, key: u32) -> u32 {
        self.ready.iter().find(|(id, _)| *id == key).unwrap().1
    }
}

impl Dispatch<Management, ()> for Client {
    fn event(
        state: &mut Self,
        _: &Management,
        event: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.colors.management.push(event);
    }
}

impl Dispatch<Representation, ()> for Client {
    fn event(
        state: &mut Self,
        _: &Representation,
        event: representation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.colors.representations.push(event);
    }
}

impl Dispatch<wl_output::WlOutput, ()> for Client {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_output::Event::Done) {
            state.colors.events.push(Change::Done);
        }
    }
}

impl Dispatch<wl_shm::WlShm, ()> for Client {
    fn event(
        state: &mut Self,
        _: &wl_shm::WlShm,
        event: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_shm::Event::Format {
            format: WEnum::Value(format),
        } = event
        {
            state.colors.shm.push(format);
        }
    }
}

impl Dispatch<Head, ()> for Client {
    fn event(
        state: &mut Self,
        _: &Head,
        event: head::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert!(matches!(event, head::Event::ImageDescriptionChanged));
        state.colors.events.push(Change::Description);
    }
}

impl Dispatch<Preference, ()> for Client {
    fn event(
        state: &mut Self,
        _: &Preference,
        event: feedback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let feedback::Event::PreferredChanged { identity } = event else {
            panic!("unexpected preference event")
        };
        state.colors.events.push(Change::Preferred(identity));
    }
}

impl Dispatch<Image, u32> for Client {
    fn event(
        state: &mut Self,
        _: &Image,
        event: image::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            image::Event::Ready { identity } => {
                assert_ne!(identity, 0);
                state.colors.ready.push((*id, identity));
            }
            image::Event::Failed {
                cause: WEnum::Value(cause),
                ..
            } => state.colors.failed.push((*id, cause)),
            _ => panic!("unexpected image event"),
        }
    }
}

impl Dispatch<Information, ()> for Client {
    fn event(
        state: &mut Self,
        _: &Information,
        event: info::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.colors.info.push(event);
    }
}

delegate_noop!(Client: ignore params::WpImageDescriptionCreatorParamsV1);
delegate_noop!(Client: ignore managed::WpColorManagementSurfaceV1);
delegate_noop!(Client: ignore represented::WpColorRepresentationSurfaceV1);

fn image(peer: &Peer, id: u32, primaries: Primaries, transfer: Transfer) -> Image {
    let qh = peer.events.handle();
    let creator = peer
        .client
        .colors
        .management()
        .create_parametric_creator(&qh, ());
    creator.set_primaries_named(primaries);
    creator.set_tf_named(transfer);
    creator.create(&qh, id)
}

#[test]
#[ignore = "requires isolated Lavapipe and /dev/udmabuf"]
fn tagged_commits_follow_the_sample_through_fences_and_parent_commits() {
    Runtime::new().unwrap().block_on(async {
        let mut peer = Peer::new(true);
        let parent = peer.surface();
        let child = peer.surface();
        let qh = peer.events.handle();
        let _role = peer
            .client
            .sub
            .as_ref()
            .unwrap()
            .get_subsurface(&child, &parent, &qh, ());
        let manager = peer.client.colors.management().clone();
        let representation = peer.client.colors.representation().clone();
        let managed = manager.get_surface(&child, &qh, ());
        let represented = representation.get_surface(&child, &qh, ());
        let pq = image(&peer, 1, Primaries::Bt2020, Transfer::St2084Pq);
        manager.destroy();
        representation.destroy();
        attach(&child, &peer.shm(1, 8));
        attach(&parent, &peer.shm(2, 32));
        peer.turn();
        assert_eq!(peer.client.colors.ready.len(), 1);
        let previous = peer.current(&child).unwrap();
        assert_eq!(previous.color, Color::SRGB);
        managed.set_image_description(&pq, RenderIntent::Perceptual);
        pq.destroy();
        represented.set_alpha_mode(AlphaMode::Straight);
        represented.set_coefficients_and_range(Coefficients::Identity, Range::Full);
        child.damage_buffer(2, 1, 5, 7);
        attach(&child, &peer.dma(3));
        child.damage(1, 1, 1, 1);
        managed.unset_image_description();
        represented.set_alpha_mode(AlphaMode::PremultipliedOptical);
        peer.turn();
        assert_eq!(peer.current(&child).unwrap().commit, previous.commit);
        parent.commit();
        peer.turn();
        let waiting = peer.current(&child).unwrap();
        assert_eq!(waiting.color, Color::SRGB);
        assert!(waiting.damage.is_empty());
        peer.wait_for_change(&child, previous.commit).await;
        let visible = peer.current(&child).unwrap();
        assert_eq!(visible.color, Color::PQ.with_alpha(Alpha::Straight));
        assert_eq!(
            visible.damage.as_slice(),
            [Damage::Buffer(Rectangle::new((2, 1).into(), (5, 7).into()))]
        );
        assert_eq!(peer.current(&parent).unwrap().color, Color::SRGB);
        child.commit();
        represented.destroy();
        managed.destroy();
        parent.commit();
        peer.turn();
        let state_only = peer.current(&child).unwrap();
        assert!(Rc::ptr_eq(&visible.content, &state_only.content));
        assert_eq!(state_only.color, Color::SRGB.with_alpha(Alpha::Linear));
        assert_eq!(
            state_only.damage.as_slice(),
            [Damage::Surface(Rectangle::new(
                (1, 1).into(),
                (1, 1).into()
            ))]
        );
        child.commit();
        parent.commit();
        peer.turn();
        assert_eq!(peer.current(&child).unwrap().color, Color::SRGB);
        assert_eq!(visible.color, Color::PQ.with_alpha(Alpha::Straight));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe, KVM timeline device and /dev/udmabuf"]
fn late_acquire_cannot_recolor_the_replacement() {
    use drm_ffi::syncobj;

    let mut peer = Peer::new(true);
    let qh = peer.events.handle();
    let surface = peer.surface();
    let managed = peer
        .client
        .colors
        .management()
        .get_surface(&surface, &qh, ());
    let pq = image(&peer, 10, Primaries::Bt2020, Transfer::St2084Pq);
    attach(&surface, &peer.shm(1, 24));
    peer.turn();
    let initial = peer.current(&surface).unwrap();
    let device = timeline_device(&mut peer);
    let manager = peer.client.explicit.as_ref().unwrap();
    let (producer, first) = timeline(&device);
    let (consumer, second) = timeline(&device);
    let extension = manager.get_surface(&surface, &qh, ());
    let acquire = manager.import_timeline(first.as_fd(), &qh, ());
    let release = manager.import_timeline(second.as_fd(), &qh, ());
    extension.set_acquire_point(&acquire, 0, 7);
    extension.set_release_point(&release, 0, 8);
    managed.set_image_description(&pq, RenderIntent::Perceptual);
    surface.damage_buffer(1, 0, 3, 1);
    attach(&surface, &peer.dma(2));
    extension.destroy();
    peer.turn();
    let waiting = peer.current(&surface).unwrap();
    assert_eq!(waiting.commit, initial.commit);
    assert_eq!(waiting.color, Color::SRGB);
    assert!(waiting.damage.is_empty());

    managed.destroy();
    surface.damage(10, 0, 1, 1);
    attach(&surface, &peer.shm(3, 24));
    peer.turn();
    let mut released = [0];
    syncobj::query(device.as_fd(), &[consumer], &mut released, false).unwrap();
    assert_eq!(released, [8]);
    let replacement = peer.current(&surface).unwrap();
    assert_ne!(replacement.commit, initial.commit);
    assert_eq!(replacement.color, Color::SRGB);
    assert_eq!(
        replacement.damage.as_slice(),
        [
            Damage::Buffer(Rectangle::new((1, 0).into(), (3, 1).into())),
            Damage::Surface(Rectangle::new((10, 0).into(), (1, 1).into())),
        ]
    );
    syncobj::timeline_signal(device.as_fd(), &[producer], &[7]).unwrap();
    peer.turn();
    let current = peer.current(&surface).unwrap();
    assert_eq!(current.commit, replacement.commit);
    assert_eq!(current.color, Color::SRGB);
    assert!(Rc::ptr_eq(&current.content, &replacement.content));
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn output_images_are_immutable_and_preferences_follow_confirmed_heads() {
    let mut peer = Peer::new(true);
    let qh = peer.events.handle();
    let surface = peer.surface();
    let wire = &peer.client.colors;
    let resource = wire.output.as_ref().unwrap().clone();
    let head = wire.management().get_output(&resource, &qh, ());
    let feedback = wire.management().get_surface_feedback(&surface, &qh, ());
    let old = head.get_image_description(&qh, 1);
    feedback.get_preferred(&qh, 2);
    peer.turn();
    let sdr = peer.client.colors.identity(1);
    assert_eq!(sdr, peer.client.colors.identity(2));
    peer.client.colors.events.clear();
    let server_surface: WlSurface = peer
        .peer
        .object_from_protocol_id(
            &peer.session.server.display.handle(),
            surface.id().protocol_id(),
        )
        .unwrap();
    let output = peer.session.state.heads[0].output.clone();
    color::preferred(&server_surface, Some(&output));
    let hdr = Destination::hdr10(203, 1000).unwrap();
    color::output(&output, Some(hdr));
    color::output(&output, Some(hdr));
    color::preferred(&server_surface, Some(&output));
    let pq = head.get_image_description(&qh, 3);
    feedback.get_preferred_parametric(&qh, 4);
    old.get_information(&qh, ());
    peer.turn();
    let wire = &mut peer.client.colors;
    let tagged = wire.identity(3);
    assert_ne!(sdr, tagged);
    assert_eq!(tagged, wire.identity(4));
    assert_eq!(
        wire.events,
        [Change::Description, Change::Done, Change::Preferred(tagged)]
    );
    assert!(matches!(
        wire.info.as_slice(),
        [
            info::Event::Primaries { .. },
            info::Event::PrimariesNamed {
                primaries: WEnum::Value(Primaries::Srgb)
            },
            info::Event::TfNamed {
                tf: WEnum::Value(Transfer::Srgb)
            },
            info::Event::Luminances {
                min_lum: 2000,
                max_lum: 80,
                reference_lum: 80
            },
            info::Event::TargetPrimaries { .. },
            info::Event::TargetLuminance { max_lum: 80, .. },
            info::Event::Done
        ]
    ));
    wire.info.clear();
    wire.events.clear();
    resource.release();
    peer.turn();
    color::output(&output, Some(Destination::hdr10(203, 400).unwrap()));
    head.get_image_description(&qh, 5);
    pq.get_information(&qh, ());
    peer.turn();
    let wire = &mut peer.client.colors;
    assert_ne!(tagged, wire.identity(5));
    assert_eq!(
        wire.events,
        [Change::Description, Change::Preferred(wire.identity(5))]
    );
    assert!(matches!(
        wire.info.as_slice(),
        [
            info::Event::Primaries {
                r_x: 708000,
                w_y: 329000,
                ..
            },
            info::Event::PrimariesNamed {
                primaries: WEnum::Value(Primaries::Bt2020)
            },
            info::Event::TfNamed {
                tf: WEnum::Value(Transfer::St2084Pq)
            },
            info::Event::Luminances {
                min_lum: 50,
                max_lum: 10000,
                reference_lum: 203
            },
            info::Event::TargetPrimaries { .. },
            info::Event::TargetLuminance { max_lum: 1000, .. },
            info::Event::Done
        ]
    ));
    wire.events.clear();
    color::output(&output, None);
    head.get_image_description(&qh, 6);
    feedback.get_preferred(&qh, 7);
    peer.turn();
    let wire = &peer.client.colors;
    assert_eq!(wire.failed, [(6, image::Cause::NoOutput)]);
    assert_eq!(wire.identity(7), sdr);
    assert_eq!(wire.events, [Change::Preferred(sdr)]);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn non_ready_descriptions_and_forbidden_requests_are_protocol_errors() {
    fn reject(
        send: impl FnOnce(&Peer, &QueueHandle<Client>, &wl_surface::WlSurface) -> (u32, u32),
    ) {
        let mut peer = Peer::new(true);
        let surface = peer.surface();
        let (object, code) = send(&peer, &peer.events.handle(), &surface);
        let error = peer.protocol_error().unwrap();
        assert_eq!((error.object_id, error.code), (object, code));
    }

    reject(|peer, qh, surface| {
        let failed = image(peer, 1, Primaries::Srgb, Transfer::St2084Pq);
        let extension = peer.client.colors.management().get_surface(surface, qh, ());
        extension.set_image_description(&failed, RenderIntent::Perceptual);
        (
            extension.id().protocol_id(),
            managed::Error::ImageDescription as u32,
        )
    });
    reject(|peer, qh, surface| {
        let pq = image(peer, 1, Primaries::Bt2020, Transfer::St2084Pq);
        let extension = peer.client.colors.management().get_surface(surface, qh, ());
        extension.set_image_description(&pq, RenderIntent::Absolute);
        (
            extension.id().protocol_id(),
            managed::Error::RenderIntent as u32,
        )
    });
    reject(|peer, qh, surface| {
        let manager = peer.client.colors.management();
        manager.get_surface(surface, qh, ());
        manager.get_surface(surface, qh, ());
        (
            manager.id().protocol_id(),
            manager::Error::SurfaceExists as u32,
        )
    });
    reject(|peer, qh, surface| {
        let feedback = peer
            .client
            .colors
            .management()
            .get_surface_feedback(surface, qh, ());
        surface.destroy();
        feedback.get_preferred(qh, 1);
        (feedback.id().protocol_id(), feedback::Error::Inert as u32)
    });
    reject(|peer, qh, surface| {
        let represented = peer
            .client
            .colors
            .representation()
            .get_surface(surface, qh, ());
        represented.set_chroma_location(represented::ChromaLocation::Type0);
        surface.commit();
        attach(surface, &peer.shm(10, 2));
        (
            represented.id().protocol_id(),
            represented::Error::PixelFormat as u32,
        )
    });
    reject(|peer, qh, _| {
        let creator = peer
            .client
            .colors
            .management()
            .create_parametric_creator(qh, ());
        creator.set_tf_named(Transfer::Srgb);
        creator.set_tf_named(Transfer::St2084Pq);
        (creator.id().protocol_id(), params::Error::AlreadySet as u32)
    });
    reject(|peer, qh, _| {
        let creator = peer
            .client
            .colors
            .management()
            .create_parametric_creator(qh, ());
        creator.set_tf_named(Transfer::St2084Pq);
        creator.set_primaries_named(Primaries::Bt2020);
        creator.set_max_cll(400);
        creator.set_max_fall(401);
        let id = creator.id().protocol_id();
        creator.create(qh, 1);
        (id, params::Error::InvalidLuminance as u32)
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn ten_bit_shm_keeps_its_real_format_and_crossed_parameters_fail_gracefully() {
    let mut peer = Peer::new(true);
    let surface = peer.surface();
    let failed = image(&peer, 1, Primaries::Bt2020, Transfer::Srgb);
    let pq = image(&peer, 2, Primaries::Bt2020, Transfer::St2084Pq);
    let managed = peer
        .client
        .colors
        .management()
        .get_surface(&surface, &peer.events.handle(), ());
    peer.turn();
    assert_eq!(peer.client.colors.failed, [(1, image::Cause::Unsupported)]);
    failed.destroy();
    managed.set_image_description(&pq, RenderIntent::Perceptual);
    for (id, code, format) in [
        (1, wl_shm::Format::Xrgb2101010, Format::Xrgb2101010),
        (2, wl_shm::Format::Argb2101010, Format::Argb2101010),
    ] {
        assert!(peer.client.colors.shm.contains(&code));
        attach(&surface, &peer.shm_format(id, 8, code));
        peer.turn();
        let sample = peer.current(&surface).unwrap();
        assert_eq!(sample.content.layout.format, format);
        assert_eq!(sample.color, Color::PQ);
        assert!(sample.content.texture().is_some());
    }
    assert_eq!(peer.client.released, [1, 2]);
}
