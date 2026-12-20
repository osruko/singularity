use crate::camera::Camera;
use glium::framebuffer::SimpleFrameBuffer;
use glium::glutin::config::ConfigTemplateBuilder;
use glium::glutin::context::{ContextApi, ContextAttributesBuilder, GlProfile, Version};
use glium::glutin::display::GetGlDisplay;
use glium::glutin::prelude::*;
use glium::glutin::surface::WindowSurface;
use glium::implement_vertex;
use glium::texture::{MipmapsOption, Texture2d, UncompressedFloatFormat};
use glium::winit::application::ApplicationHandler;
use glium::winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use glium::winit::event_loop::ActiveEventLoop;
use glium::winit::keyboard::{KeyCode, PhysicalKey};
use glium::winit::raw_window_handle::HasWindowHandle;
use glium::winit::window::{Window, WindowId};
use glium::Surface;
use glutin_winit::DisplayBuilder;
use std::io::Write;
use std::num::NonZeroU32;
use std::process::{Child, ChildStdin, Command, Stdio};

#[derive(Copy, Clone)]
struct Vertex2D {
    position: [f32; 2],
}
implement_vertex!(Vertex2D, position);

#[derive(Copy, Clone)]
struct Vertex3D {
    position: [f32; 3],
}
implement_vertex!(Vertex3D, position);

struct RecordConfig {
    frames: usize,
    width: u32,
    height: u32,
    fps: u32,
    output: String,
    orbit_speed: f32,
}

impl RecordConfig {
    fn from_env() -> Option<Self> {
        let frames = std::env::var("RECORD_FRAMES")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&n| n > 0)?;

        let width = std::env::var("RECORD_WIDTH")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(1280);
        let height = std::env::var("RECORD_HEIGHT")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(720);
        let fps = std::env::var("RECORD_FPS")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(30);
        let output = std::env::var("RECORD_OUT").unwrap_or_else(|_| "singularity.mp4".to_string());
        let orbit_speed = std::env::var("RECORD_ORBIT_SPEED")
            .ok()
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(0.015);

        Some(Self {
            frames,
            width,
            height,
            fps,
            output,
            orbit_speed,
        })
    }
}

struct FfmpegPipe {
    child: Child,
    stdin: Option<ChildStdin>,
}

impl FfmpegPipe {
    fn spawn(width: u32, height: u32, fps: u32, output: &str) -> std::io::Result<Self> {
        let size_arg = format!("{width}x{height}");
        let fps_arg = fps.to_string();

        let mut child = Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "rawvideo",
                "-pixel_format",
                "rgba",
                "-video_size",
                &size_arg,
                "-framerate",
                &fps_arg,
                "-i",
                "-",
                "-vf",
                "vflip",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                output,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("failed to open ffmpeg stdin"))?;

        Ok(Self {
            child,
            stdin: Some(stdin),
        })
    }

    fn write_rgba_frame(&mut self, rgba: &[u8]) -> std::io::Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| std::io::Error::other("ffmpeg stdin already closed"))?;
        stdin.write_all(rgba)
    }

    fn finish(mut self) -> std::io::Result<()> {
        drop(self.stdin.take());
        let status = self.child.wait()?;
        if !status.success() {
            return Err(std::io::Error::other(format!(
                "ffmpeg exited with status: {status}"
            )));
        }
        Ok(())
    }
}

impl Drop for FfmpegPipe {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}

pub struct App {
    display: Option<glium::Display<WindowSurface>>,
    window: Option<Window>,
    rs: f64,
    camera: Camera,
    last_cursor: (f64, f64),

    quad_program: Option<glium::Program>,
    quad_vertex_buffer: Option<glium::VertexBuffer<Vertex2D>>,

    // Grid rendering
    grid_program: Option<glium::Program>,
    grid_vertex_buffer: Option<glium::VertexBuffer<Vertex3D>>,
    grid_index_buffer: Option<glium::IndexBuffer<u32>>,

    show_grid: bool,

    // Offline recording state
    record_config: Option<RecordConfig>,
    recorded_frames: usize,
    ffmpeg_pipe: Option<FfmpegPipe>,
    offscreen_color: Option<Texture2d>,
    offscreen_depth: Option<glium::framebuffer::DepthRenderBuffer>,
}

impl Default for App {
    fn default() -> Self {
        let mut camera = Camera::default();
        camera.radius = 6.0;
        let rs = 0.5_f64;

        App {
            display: None,
            window: None,
            rs,
            camera,
            last_cursor: (0.0, 0.0),
            grid_program: None,
            grid_vertex_buffer: None,
            grid_index_buffer: None,
            quad_program: None,
            quad_vertex_buffer: None,
            show_grid: true,
            record_config: RecordConfig::from_env(),
            recorded_frames: 0,
            ffmpeg_pipe: None,
            offscreen_color: None,
            offscreen_depth: None,
        }
    }
}

impl App {
    /// Generate Flamm's paraboloid grid mesh
    fn generate_grid(
        &self,
        display: &glium::Display<WindowSurface>,
    ) -> (glium::VertexBuffer<Vertex3D>, glium::IndexBuffer<u32>) {
        const GRID_SIZE: usize = 25;
        const SPACING: f32 = 0.4;
        const NAN_MARKER: f32 = f32::NAN;

        let rs = self.rs as f32;

        let max_r = (GRID_SIZE as f32 * SPACING / 2.0) * std::f32::consts::SQRT_2;
        let offset = 2.0 * (rs * (max_r - rs)).sqrt();

        let mut vertices = Vec::new();

        for z in 0..=GRID_SIZE {
            for x in 0..=GRID_SIZE {
                let world_x = (x as f32 - GRID_SIZE as f32 / 2.0) * SPACING;
                let world_z = (z as f32 - GRID_SIZE as f32 / 2.0) * SPACING;

                let r = (world_x * world_x + world_z * world_z).sqrt();

                if r > rs {
                    let y = 2.0 * (rs * (r - rs)).sqrt() - offset;
                    vertices.push(Vertex3D {
                        position: [world_x, y, world_z],
                    });
                } else {
                    vertices.push(Vertex3D {
                        position: [NAN_MARKER, NAN_MARKER, NAN_MARKER],
                    });
                }
            }
        }

        let mut indices = Vec::new();
        let valid = |i: usize| !vertices[i].position[0].is_nan();

        for z in 0..GRID_SIZE {
            for x in 0..GRID_SIZE {
                let i = z * (GRID_SIZE + 1) + x;

                if valid(i) && valid(i + 1) {
                    indices.push(i as u32);
                    indices.push((i + 1) as u32);
                }

                if valid(i) && valid(i + GRID_SIZE + 1) {
                    indices.push(i as u32);
                    indices.push((i + GRID_SIZE + 1) as u32);
                }
            }
        }

        let vb = glium::VertexBuffer::new(display, &vertices).unwrap();
        let ib =
            glium::IndexBuffer::new(display, glium::index::PrimitiveType::LinesList, &indices)
                .unwrap();

        (vb, ib)
    }

    fn build_display(
        event_loop: &ActiveEventLoop,
    ) -> Result<(Window, glium::Display<WindowSurface>), Box<dyn std::error::Error>> {
        let window_attributes = Window::default_attributes().with_title("singularity");

        let template = ConfigTemplateBuilder::new()
            .with_alpha_size(8)
            .with_depth_size(24);

        let display_builder =
            DisplayBuilder::new().with_window_attributes(Some(window_attributes));

        let (window, gl_config) = display_builder.build(event_loop, template, |configs| {
            configs
                .reduce(|accum, config| {
                    if config.depth_size() > accum.depth_size() {
                        config
                    } else {
                        accum
                    }
                })
                .expect("no GL config matched template")
        })?;

        let window = window.ok_or("DisplayBuilder did not create a winit Window")?;
        let gl_display = gl_config.display();

        let raw_window_handle = window.window_handle().ok().map(|h| h.as_raw());

        let core_attrs = ContextAttributesBuilder::new()
            .with_profile(GlProfile::Core)
            .with_context_api(ContextApi::OpenGl(Some(Version::new(3, 3))))
            .build(raw_window_handle);

        let gles_attrs = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(Some(Version::new(3, 0))))
            .build(raw_window_handle);

        let not_current_context = unsafe {
            gl_display
                .create_context(&gl_config, &core_attrs)
                .or_else(|_| gl_display.create_context(&gl_config, &gles_attrs))?
        };

        let size = window.inner_size();
        let width = NonZeroU32::new(size.width.max(1)).unwrap();
        let height = NonZeroU32::new(size.height.max(1)).unwrap();

        let surface_attrs =
            glium::glutin::surface::SurfaceAttributesBuilder::<WindowSurface>::new().build(
                raw_window_handle.ok_or("missing raw window handle")?,
                width,
                height,
            );

        let surface = unsafe { gl_display.create_window_surface(&gl_config, &surface_attrs)? };
        let current_context = not_current_context.make_current(&surface)?;

        let display = glium::Display::from_context_surface(current_context, surface)?;
        Ok((window, display))
    }

    fn render_scene<S: Surface>(&self, target: &mut S) {
        target.clear_color_and_depth((0.0, 0.0, 0.0, 1.0), 1.0);

        let (width, height) = target.get_dimensions();
        let aspect = width as f32 / height.max(1) as f32;

        let view = self.camera.view_matrix();
        let proj = self.camera.projection_matrix(aspect, 60.0_f32.to_radians());
        let view_proj = proj * view;

        if let (Some(quad_prog), Some(quad_vb)) = (&self.quad_program, &self.quad_vertex_buffer) {
            let (forward, right, up) = self.camera.basis();
            let cam_pos = self.camera.position();

            let quad_params = glium::DrawParameters {
                depth: glium::Depth {
                    test: glium::draw_parameters::DepthTest::IfLessOrEqual,
                    write: true,
                    ..Default::default()
                },
                ..Default::default()
            };

            let indices = glium::index::NoIndices(glium::index::PrimitiveType::TriangleStrip);

            target
                .draw(
                    quad_vb,
                    &indices,
                    quad_prog,
                    &glium::uniform! {
                        cam_pos: cam_pos.to_array(),
                        cam_forward: forward.to_array(),
                        cam_right: right.to_array(),
                        cam_up: up.to_array(),
                        fov: self.camera.fov_degrees.to_radians(),
                        aspect: aspect,
                        rs: self.rs as f32,
                        disk_inner: (self.rs as f32) * 3.0,
                        disk_outer: (self.rs as f32) * 6.0,
                        view_proj: view_proj.to_cols_array_2d(),
                    },
                    &quad_params,
                )
                .unwrap();
        }

        if self.show_grid {
            if let (Some(grid_prog), Some(grid_vb), Some(grid_ib)) = (
                &self.grid_program,
                &self.grid_vertex_buffer,
                &self.grid_index_buffer,
            ) {
                let grid_params = glium::DrawParameters {
                    blend: glium::Blend::alpha_blending(),
                    depth: glium::Depth {
                        test: glium::draw_parameters::DepthTest::IfLess,
                        write: true,
                        ..Default::default()
                    },
                    ..Default::default()
                };

                target
                    .draw(
                        grid_vb,
                        grid_ib,
                        grid_prog,
                        &glium::uniform! {
                            view_proj: view_proj.to_cols_array_2d(),
                        },
                        &grid_params,
                    )
                    .unwrap();
            }
        }
    }

    fn init_recording(&mut self, display: &glium::Display<WindowSurface>) {
        let Some(cfg) = &self.record_config else {
            return;
        };

        let color_tex = Texture2d::empty_with_format(
            display,
            UncompressedFloatFormat::U8U8U8U8,
            MipmapsOption::NoMipmap,
            cfg.width,
            cfg.height,
        )
        .expect("failed to allocate offscreen color texture");

        let depth_rb = glium::framebuffer::DepthRenderBuffer::new(
            display,
            glium::texture::DepthFormat::F32,
            cfg.width,
            cfg.height,
        )
        .expect("failed to allocate offscreen depth buffer");

        let pipe = FfmpegPipe::spawn(cfg.width, cfg.height, cfg.fps, &cfg.output)
            .expect("failed to spawn ffmpeg");

        self.offscreen_color = Some(color_tex);
        self.offscreen_depth = Some(depth_rb);
        self.ffmpeg_pipe = Some(pipe);
    }

    fn finish_recording(&mut self) {
        if let Some(pipe) = self.ffmpeg_pipe.take() {
            if let Err(err) = pipe.finish() {
                eprintln!("ffmpeg finish error: {err}");
            }
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let (window, display) = match Self::build_display(event_loop) {
            Ok(pair) => pair,
            Err(err) => {
                eprintln!("failed to initialize glium display: {err}");
                event_loop.exit();
                return;
            }
        };

        let quad_vertex_shader = include_str!("../shaders/quad.vert");
        let quad_fragment_shader = include_str!("../shaders/quad.frag");
        let quad_program = glium::Program::from_source(
            &display,
            quad_vertex_shader,
            quad_fragment_shader,
            None,
        )
        .unwrap();

        let quad_verts = vec![
            Vertex2D { position: [-1.0, -1.0] },
            Vertex2D { position: [1.0, -1.0] },
            Vertex2D { position: [-1.0, 1.0] },
            Vertex2D { position: [1.0, 1.0] },
        ];
        let quad_vb = glium::VertexBuffer::new(&display, &quad_verts).unwrap();

        let grid_vertex_shader = include_str!("../shaders/grid.vert");
        let grid_fragment_shader = include_str!("../shaders/grid.frag");
        let grid_program = glium::Program::from_source(
            &display,
            grid_vertex_shader,
            grid_fragment_shader,
            None,
        )
        .unwrap();

        let (grid_vb, grid_ib) = self.generate_grid(&display);

        self.init_recording(&display);

        self.window = Some(window);
        self.display = Some(display);
        self.grid_program = Some(grid_program);
        self.grid_vertex_buffer = Some(grid_vb);
        self.grid_index_buffer = Some(grid_ib);
        self.quad_program = Some(quad_program);
        self.quad_vertex_buffer = Some(quad_vb);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                self.finish_recording();
                event_loop.exit();
            }
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        physical_key: PhysicalKey::Code(KeyCode::KeyG),
                        state: ElementState::Pressed,
                        repeat: false,
                        ..
                    },
                ..
            } => {
                self.show_grid = !self.show_grid;
            }

            WindowEvent::MouseInput { state, button, .. } => {
                if button == MouseButton::Left {
                    match state {
                        ElementState::Pressed => {
                            self.camera.start_drag(self.last_cursor.0, self.last_cursor.1);
                        }
                        ElementState::Released => self.camera.end_drag(),
                    }
                }
            }

            WindowEvent::CursorMoved { position, .. } => {
                self.last_cursor = (position.x, position.y);
                self.camera.mouse_moved(position.x, position.y);
            }

            WindowEvent::MouseWheel { delta, .. } => {
                let y = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => (p.y / 20.0) as f32,
                };
                self.camera.scroll(y);
            }

            WindowEvent::RedrawRequested => {
                let display = self.display.as_ref().unwrap();

                if let (Some(cfg), Some(color_tex), Some(depth_rb)) = (
                    self.record_config.as_ref(),
                    self.offscreen_color.as_ref(),
                    self.offscreen_depth.as_ref(),
                ) {
                    let orbit_speed = cfg.orbit_speed;
                    let target_frames = cfg.frames;

                    let mut fb = SimpleFrameBuffer::with_depth_buffer(display, color_tex, depth_rb)
                        .expect("failed to create offscreen framebuffer");
                    self.render_scene(&mut fb);

                    let pbo = color_tex.read_to_pixel_buffer();
                    let pixels: Vec<(u8, u8, u8, u8)> = pbo.read().expect("failed to read PBO");
                    let mut rgba = Vec::with_capacity(pixels.len() * 4);
                    for (r, g, b, a) in pixels {
                        rgba.extend_from_slice(&[r, g, b, a]);
                    }

                    if let Some(pipe) = self.ffmpeg_pipe.as_mut() {
                        pipe.write_rgba_frame(&rgba)
                            .expect("failed to write frame to ffmpeg");
                    }

                    self.recorded_frames += 1;
                    self.camera.azimuth += orbit_speed;

                    if self.recorded_frames >= target_frames {
                        self.finish_recording();
                        event_loop.exit();
                        return;
                    }
                }

                let mut frame = display.draw();
                self.render_scene(&mut frame);
                frame.finish().unwrap();
            }

            WindowEvent::Resized(size) => {
                if let Some(display) = &self.display {
                    display.resize(size.into());
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }
            _ => (),
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }
}
