//! Pure-Rust Multi-Mouse Swarm + Mouse-POV Camera + Multi-Surface Wall mode.
//! Zero external crates (`std` only) — reuses the 15-bone GPU-skinned obsidian mouse rig
//! and writes volumetric file-node pillars, data filaments, and host portal arches into `GeometrySink`.

use crate::brain::{compute_bone_matrices, Pose};
use crate::props::GeometrySink;
use std::f32::consts::PI;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwarmMouseState {
    Idle,
    ScurryingToFile,
    ReadingFile,
    EditingFile,
    TunnelingToHost,
    WorkingOnHost,
}

impl SwarmMouseState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "IDLE",
            Self::ScurryingToFile => "SCURRYING",
            Self::ReadingFile => "READING",
            Self::EditingFile => "EDITING",
            Self::TunnelingToHost => "TUNNELING",
            Self::WorkingOnHost => "REMOTE",
        }
    }
}

#[derive(Clone, Debug)]
pub struct SwarmMouse {
    #[allow(dead_code)]
    pub id: String,
    pub label: String,
    /// 0 = obsidian/local, 4 = amber/SSH, 5 = cyan/researcher
    pub role_mat: u32,
    pub pos: [f32; 3],
    pub yaw: f32,
    pub target_pos: [f32; 3],
    pub state: SwarmMouseState,
    pub active_file: String,
    pub active_host: String,
    pub walk_phase: f32,
    pub tunnel_t: f32,
    pub bone_mats: [[f32; 16]; 15],
}

#[derive(Clone, Debug)]
pub struct FileNode {
    pub path: String,
    pub pos: [f32; 3],
    pub pulse: f32,
    pub being_edited: bool,
}

#[derive(Clone, Debug)]
pub struct HostPortalTile {
    pub host: String,
    pub pos: [f32; 3],
    pub active_mice: usize,
    pub is_ssh: bool,
}

pub struct SwarmWorld {
    pub mice: Vec<SwarmMouse>,
    pub files: Vec<FileNode>,
    pub hosts: Vec<HostPortalTile>,
    /// `None` = overview camera, `Some(i)` = Mouse-POV camera riding behind/on mouse `i`
    pub pov_mouse_idx: Option<usize>,
    pub demo_mode: bool,
}

fn identity_bones() -> [[f32; 16]; 15] {
    compute_bone_matrices(&Pose::default())
}

fn wrap_angle(mut a: f32) -> f32 {
    while a > PI {
        a -= PI * 2.0;
    }
    while a < -PI {
        a += PI * 2.0;
    }
    a
}

/// Apply world-space scale, yaw rotation, and translation to each of the 15 column-major bone matrices.
fn apply_world_transform_to_bones(
    local_bones: &[[f32; 16]; 15],
    pos: [f32; 3],
    yaw: f32,
    scale: f32,
) -> [[f32; 16]; 15] {
    let (sy, cy) = yaw.sin_cos();
    // Column-major T * R_y(yaw) * S(scale)
    let w = [
        cy * scale,  0.0,   -sy * scale, 0.0,
        0.0,         scale,  0.0,        0.0,
        sy * scale,  0.0,    cy * scale, 0.0,
        pos[0],      pos[1], pos[2],     1.0,
    ];
    let mut out = [[0.0_f32; 16]; 15];
    for (idx, b) in local_bones.iter().enumerate() {
        let mut r = [0.0_f32; 16];
        for c in 0..4 {
            for row in 0..4 {
                r[c * 4 + row] = w[row] * b[c * 4]
                    + w[4 + row] * b[c * 4 + 1]
                    + w[8 + row] * b[c * 4 + 2]
                    + w[12 + row] * b[c * 4 + 3];
            }
        }
        out[idx] = r;
    }
    out
}

impl SwarmWorld {
    /// Populate the 4-mouse, 6-file, 3-host autonomous Swarm War-Room demo.
    pub fn new_demo() -> Self {
        let files = vec![
            FileNode { path: "src/main.rs".into(), pos: [-2.4, 0.0, -1.3], pulse: 0.2, being_edited: false },
            FileNode { path: "src/portal_ipc.rs".into(), pos: [-0.9, 0.0, -2.0], pulse: 0.4, being_edited: false },
            FileNode { path: "src/brain.rs".into(), pos: [0.9, 0.0, -2.0], pulse: 0.3, being_edited: false },
            FileNode { path: "src/gl_renderer.rs".into(), pos: [2.4, 0.0, -1.3], pulse: 0.5, being_edited: false },
            FileNode { path: "fleet.toml".into(), pos: [-1.7, 0.0, 1.3], pulse: 0.1, being_edited: false },
            FileNode { path: "burrow.rs".into(), pos: [1.7, 0.0, 1.3], pulse: 0.2, being_edited: false },
        ];

        let hosts = vec![
            HostPortalTile { host: "onyx-linux".into(), pos: [0.0, 0.0, 2.7], active_mice: 1, is_ssh: false },
            HostPortalTile { host: "winhost".into(), pos: [-3.5, 0.0, 0.4], active_mice: 1, is_ssh: true },
            HostPortalTile { host: "userb".into(), pos: [3.5, 0.0, 0.4], active_mice: 1, is_ssh: true },
        ];

        let bones = identity_bones();
        let mice = vec![
            SwarmMouse {
                id: "modsy-main".into(),
                label: "Modsy-Main".into(),
                role_mat: 0,
                pos: [-1.4, 0.0, 0.6],
                yaw: 0.0,
                target_pos: files[0].pos,
                state: SwarmMouseState::ScurryingToFile,
                active_file: files[0].path.clone(),
                active_host: "onyx-linux".into(),
                walk_phase: 0.0,
                tunnel_t: 0.0,
                bone_mats: bones,
            },
            SwarmMouse {
                id: "coder-sub".into(),
                label: "Coder-Sub".into(),
                role_mat: 5,
                pos: [1.2, 0.0, -0.5],
                yaw: 0.8,
                target_pos: files[2].pos,
                state: SwarmMouseState::EditingFile,
                active_file: files[2].path.clone(),
                active_host: "onyx-linux".into(),
                walk_phase: 1.7,
                tunnel_t: 0.0,
                bone_mats: bones,
            },
            SwarmMouse {
                id: "winhost-ops".into(),
                label: "Winhost-Ops".into(),
                role_mat: 4,
                pos: [-2.6, 0.0, 0.8],
                yaw: -1.1,
                target_pos: hosts[1].pos,
                state: SwarmMouseState::TunnelingToHost,
                active_file: files[4].path.clone(),
                active_host: "winhost".into(),
                walk_phase: 3.1,
                tunnel_t: 0.0,
                bone_mats: bones,
            },
            SwarmMouse {
                id: "userb-sync".into(),
                label: "UserB-Sync".into(),
                role_mat: 4,
                pos: [2.5, 0.0, 0.7],
                yaw: 1.4,
                target_pos: hosts[2].pos,
                state: SwarmMouseState::WorkingOnHost,
                active_file: files[5].path.clone(),
                active_host: "userb".into(),
                walk_phase: 4.4,
                tunnel_t: 0.0,
                bone_mats: bones,
            },
        ];

        Self {
            mice,
            files,
            hosts,
            pov_mouse_idx: None,
            demo_mode: true,
        }
    }

    /// Cycle camera between Overview (`None`) and each mouse's POV (`Some(0..N)`).
    pub fn cycle_pov(&mut self) {
        if self.mice.is_empty() {
            self.pov_mouse_idx = None;
            return;
        }
        self.pov_mouse_idx = match self.pov_mouse_idx {
            None => Some(0),
            Some(i) if i + 1 < self.mice.len() => Some(i + 1),
            Some(_) => None,
        };
    }

    /// Returns `(eye_pos, look_target)` for the active POV mouse at floor level.
    pub fn pov_camera(&self) -> Option<([f32; 3], [f32; 3])> {
        let idx = self.pov_mouse_idx?;
        let m = self.mice.get(idx)?;
        let (sy, cy) = m.yaw.sin_cos();
        let fwd = [sy, 0.0, cy];
        let bob = (m.walk_phase * 2.0).sin().abs() * 0.035;
        let dive_drop = if m.state == SwarmMouseState::TunnelingToHost {
            (m.tunnel_t * PI).sin() * 0.22
        } else {
            0.0
        };
        let eye = [
            m.pos[0] - fwd[0] * 1.15,
            (m.pos[1] + 0.52 + bob - dive_drop).max(0.18),
            m.pos[2] - fwd[2] * 1.15,
        ];
        let look = [
            m.pos[0] + fwd[0] * 1.65,
            m.pos[1] + 0.24 - dive_drop * 0.5,
            m.pos[2] + fwd[2] * 1.65,
        ];
        Some((eye, look))
    }

    /// Short status banner string for HUD/tooltip display.
    pub fn status_label(&self) -> String {
        match self.pov_mouse_idx.and_then(|i| self.mice.get(i)) {
            Some(m) => format!(
                "POV: {} [{}] · {} @ {}",
                m.label,
                m.state.as_str(),
                m.active_file,
                m.active_host
            ),
            None => format!(
                "SWARM OVERVIEW · {} mice · {} files · {} hosts (TAB=POV)",
                self.mice.len(),
                self.files.len(),
                self.hosts.len()
            ),
        }
    }

    /// Advance choreography, locomotion, bone matrices, file pulses, and host occupancy.
    pub fn update(&mut self, dt: f32, now_t: f32) {
        let dt = dt.clamp(0.0, 0.05);

        for f in &mut self.files {
            f.being_edited = false;
            f.pulse = (f.pulse - dt * 0.85).max(0.12);
        }
        for h in &mut self.hosts {
            h.active_mice = 0;
        }

        let n_files = self.files.len().max(1);
        let n_hosts = self.hosts.len().max(1);

        for (i, m) in self.mice.iter_mut().enumerate() {
            // Autonomous looping choreography in demo mode:
            // 16-second cycle per mouse, phase-shifted so the war room is always alive.
            if self.demo_mode {
                let cycle = (now_t + i as f32 * 4.1) % 16.0;
                let file_idx = ((now_t / 16.0).floor() as usize + i * 2) % n_files;
                let host_idx = (i + ((now_t / 32.0).floor() as usize)) % n_hosts;

                if cycle < 3.5 {
                    m.state = SwarmMouseState::ScurryingToFile;
                    m.active_file = self.files[file_idx].path.clone();
                    m.active_host = self.hosts[0].host.clone();
                    let fp = self.files[file_idx].pos;
                    let ang = i as f32 * 1.57;
                    m.target_pos = [fp[0] + ang.cos() * 0.55, 0.0, fp[2] + ang.sin() * 0.55];
                    m.tunnel_t = 0.0;
                } else if cycle < 6.0 {
                    m.state = SwarmMouseState::ReadingFile;
                    m.active_file = self.files[file_idx].path.clone();
                    self.files[file_idx].pulse = (self.files[file_idx].pulse + dt * 2.2).min(1.0);
                    m.tunnel_t = 0.0;
                } else if cycle < 9.5 {
                    m.state = SwarmMouseState::EditingFile;
                    m.active_file = self.files[file_idx].path.clone();
                    self.files[file_idx].being_edited = true;
                    self.files[file_idx].pulse = 1.0;
                    m.tunnel_t = 0.0;
                } else if cycle < 12.2 {
                    m.state = SwarmMouseState::TunnelingToHost;
                    m.active_host = self.hosts[host_idx].host.clone();
                    m.target_pos = self.hosts[host_idx].pos;
                    m.tunnel_t = ((cycle - 9.5) / 2.7).clamp(0.0, 1.0);
                } else if cycle < 15.0 {
                    m.state = SwarmMouseState::WorkingOnHost;
                    m.active_host = self.hosts[host_idx].host.clone();
                    let hp = self.hosts[host_idx].pos;
                    let orbit = now_t * 1.4 + i as f32;
                    m.target_pos = [hp[0] + orbit.cos() * 0.45, 0.0, hp[2] + orbit.sin() * 0.45];
                    m.tunnel_t = 0.0;
                } else {
                    m.state = SwarmMouseState::Idle;
                    m.tunnel_t = 0.0;
                }
            }

            // Count host occupancy
            for h in &mut self.hosts {
                if h.host == m.active_host {
                    h.active_mice += 1;
                }
            }

            // Smooth steering towards target_pos
            let dx = m.target_pos[0] - m.pos[0];
            let dz = m.target_pos[2] - m.pos[2];
            let dist = (dx * dx + dz * dz).sqrt();
            let speed = match m.state {
                SwarmMouseState::ScurryingToFile => 2.15,
                SwarmMouseState::TunnelingToHost => 2.75,
                SwarmMouseState::WorkingOnHost => 1.35,
                _ => 0.45,
            };

            let mut moving = 0.0_f32;
            if dist > 0.04 {
                let step = (speed * dt).min(dist);
                m.pos[0] += (dx / dist) * step;
                m.pos[2] += (dz / dist) * step;
                let desired_yaw = dx.atan2(dz);
                let diff = wrap_angle(desired_yaw - m.yaw);
                m.yaw = wrap_angle(m.yaw + diff * (dt * 7.5).min(1.0));
                moving = (step / (dt.max(1e-4) * 2.2)).clamp(0.0, 1.0);
                m.walk_phase += dt * (7.0 + moving * 7.5);
            } else {
                m.walk_phase += dt * 2.2;
            }

            // Vertical arc when diving into a host tunnel
            m.pos[1] = if m.state == SwarmMouseState::TunnelingToHost {
                -(m.tunnel_t * PI).sin() * 0.28
            } else {
                0.0
            };

            // Build expressive per-mouse Pose & compute 15-bone rig matrices
            let mut pose = Pose::default();
            pose.hover_y = 0.24 + (m.walk_phase * 2.0).sin().abs() * 0.06 * moving;
            pose.body_pitch = if m.state == SwarmMouseState::TunnelingToHost {
                0.28 * (m.tunnel_t * PI).sin()
            } else {
                moving * 0.14
            };
            pose.foot_l_pitch = (m.walk_phase).sin() * 0.42 * moving;
            pose.foot_r_pitch = -(m.walk_phase).sin() * 0.42 * moving;
            pose.foot_l_y = (m.walk_phase).sin().max(0.0) * 0.07 * moving;
            pose.foot_r_y = (-(m.walk_phase).sin()).max(0.0) * 0.07 * moving;
            pose.tail_phase = now_t * (3.0 + moving * 4.0) + i as f32;
            pose.tail_wag_amp = 0.28 + moving * 0.35;

            if m.state == SwarmMouseState::EditingFile {
                let tap = (now_t * 14.0 + i as f32).sin();
                pose.paw_l = [0.0, 0.10 + tap.max(0.0) * 0.08, 0.14];
                pose.paw_r = [0.0, 0.10 + (-tap).max(0.0) * 0.08, 0.14];
                pose.head_pitch = 0.12;
                pose.eye_focus = 0.8;
            } else if m.state == SwarmMouseState::ReadingFile {
                pose.head_yaw = (now_t * 2.4 + i as f32).sin() * 0.25;
                pose.ear_l = 0.15;
                pose.ear_r = 0.15;
            }

            let local_bones = compute_bone_matrices(&pose);
            m.bone_mats = apply_world_transform_to_bones(&local_bones, m.pos, m.yaw, 0.42);
        }
    }

    /// Emit lush AAA 3D Obsidian Rainforest geometry:
    /// - Sculpted obsidian-bark canopy trees + emerald crystal fronds for files (`mat 6` & `7`)
    /// - Living iridescent crystal dragonflies for running programs (`mat 9` & `7`)
    /// - Bioluminescent mushroom clusters & crystal ferns along the mossy obsidian floor (`mat 8` & `7`)
    /// - Braided obsidian root-arch burrows for connected machines (`mat 6`, `4`, `5`)
    /// - Floating golden-amber user lantern totem + drifting firefly/pollen sparks
    pub fn build_props(&self, sink: &mut GeometrySink<'_>, now_t: f32) {
        // Helper: push a faceted tapered prism (4-sided or 6-sided)
        let push_octa = |sink: &mut GeometrySink<'_>, c: [f32; 3], rx: f32, ry: f32, rz: f32, mat: u8| {
            let top = [c[0], c[1] + ry, c[2]];
            let bot = [c[0], c[1] - ry, c[2]];
            let p0 = [c[0] + rx, c[1], c[2]];
            let p1 = [c[0], c[1], c[2] + rz];
            let p2 = [c[0] - rx, c[1], c[2]];
            let p3 = [c[0], c[1], c[2] - rz];
            for (a, b) in [(p0, p1), (p1, p2), (p2, p3), (p3, p0)] {
                sink.push_tri(top, a, b, mat);
                sink.push_tri(bot, b, a, mat);
            }
        };

        // 1. Mossy obsidian forest floor grid + glowing underground root veins
        for g in -4..=4 {
            let gf = g as f32;
            let wave = (now_t * 0.8 + gf * 0.6).sin() * 0.08;
            sink.push_line([gf, -0.02, -3.4], [gf + wave, -0.02, 3.4], 6, gf * 0.15);
            if (-3..=3).contains(&g) {
                sink.push_line([-4.2, -0.02, gf], [4.2, -0.02, gf + wave], 6, gf * 0.15);
            }
        }
        // Faceted obsidian stepping stones across the clearing
        let stones: [[f32; 2]; 8] = [
            [-0.7, 0.2], [0.5, -0.3], [-1.3, -0.7], [1.4, 0.6],
            [0.1, 1.3], [-0.4, -1.5], [1.9, -0.9], [-2.0, 0.8],
        ];
        for (i, &[sx, sz]) in stones.iter().enumerate() {
            let r = 0.22 + (i % 3) as f32 * 0.05;
            push_octa(sink, [sx, 0.01, sz], r, 0.035, r * 0.85, 6);
        }

        // 2. Files as Sculpted Obsidian-Bark Canopy Trees + Emerald Crystal Fronds
        for (idx, f) in self.files.iter().enumerate() {
            let sway = (now_t * 1.4 + idx as f32 * 1.3).sin() * 0.05;
            let trunk_h = 1.05 + f.pulse * 0.42 + (idx % 3) as f32 * 0.16;
            let r_base = 0.18;
            let r_mid = 0.12;
            let r_top = 0.07;
            let cx = f.pos[0];
            let cz = f.pos[2];
            let mid_h = trunk_h * 0.55;

            // Two-tier tapered obsidian bark trunk (mat 6)
            for tier in 0..2 {
                let (y0, y1, r0, r1, ox0, ox1) = if tier == 0 {
                    (0.0, mid_h, r_base, r_mid, 0.0, sway * 0.4)
                } else {
                    (mid_h, trunk_h, r_mid, r_top, sway * 0.4, sway)
                };
                for s in 0..6 {
                    let a0 = (s as f32 / 6.0) * PI * 2.0;
                    let a1 = ((s + 1) as f32 / 6.0) * PI * 2.0;
                    let b0 = [cx + ox0 + a0.cos() * r0, y0, cz + a0.sin() * r0];
                    let b1 = [cx + ox0 + a1.cos() * r0, y0, cz + a1.sin() * r0];
                    let t0 = [cx + ox1 + a0.cos() * r1, y1, cz + a0.sin() * r1];
                    let t1 = [cx + ox1 + a1.cos() * r1, y1, cz + a1.sin() * r1];
                    sink.push_tri(b0, b1, t1, 6);
                    sink.push_tri(b0, t1, t0, 6);
                }
            }

            // Root flares anchoring tree to the mossy floor (mat 6)
            for rf in 0..4 {
                let ang = rf as f32 * (PI * 0.5) + idx as f32 * 0.4;
                let tip = [cx + ang.cos() * 0.38, 0.0, cz + ang.sin() * 0.38];
                let top = [cx + ang.cos() * 0.12, 0.24, cz + ang.sin() * 0.12];
                let side = [cx + (ang + 0.35).cos() * 0.18, 0.0, cz + (ang + 0.35).sin() * 0.18];
                sink.push_tri(top, tip, side, 6);
                sink.push_line(top, tip, if f.being_edited { 4 } else { 7 }, now_t + rf as f32 * 0.3);
            }

            // Splayed emerald crystal canopy fronds (mat 7, or amber-tipped mat 4 when being edited)
            let crown_c = [cx + sway, trunk_h, cz];
            let frond_mat: u8 = if f.being_edited { 4 } else { 7 };
            for fr in 0..6 {
                let ang = fr as f32 * (PI / 3.0) + idx as f32 * 0.35;
                let flen = 0.58 + (fr % 2) as f32 * 0.16 + f.pulse * 0.12;
                let fdroop = -0.14 + (now_t * 2.0 + fr as f32).sin() * 0.03;
                let tip = [
                    crown_c[0] + ang.cos() * flen,
                    crown_c[1] + fdroop,
                    crown_c[2] + ang.sin() * flen,
                ];
                let mid = [
                    crown_c[0] + ang.cos() * (flen * 0.48),
                    crown_c[1] + 0.12,
                    crown_c[2] + ang.sin() * (flen * 0.48),
                ];
                let perp_x = -ang.sin() * 0.15;
                let perp_z = ang.cos() * 0.15;
                let left = [mid[0] + perp_x, mid[1] - 0.03, mid[2] + perp_z];
                let right = [mid[0] - perp_x, mid[1] - 0.03, mid[2] - perp_z];
                sink.push_tri(crown_c, left, tip, frond_mat);
                sink.push_tri(crown_c, tip, right, frond_mat);
                sink.push_line(crown_c, tip, 7, now_t + fr as f32 * 0.25);
            }
            // Central glowing canopy crystal bud (mat 8)
            push_octa(sink, [crown_c[0], crown_c[1] + 0.16, crown_c[2]], 0.11, 0.18, 0.11, 8);

            // Bioluminescent spore ring when a mouse is reading/editing this file
            if f.pulse > 0.15 || f.being_edited {
                let ring_r = 0.36 + f.pulse * 0.16;
                let ring_mat: u8 = if f.being_edited { 4 } else { 8 };
                for s in 0..10 {
                    let a0 = (s as f32 / 10.0) * PI * 2.0 + now_t * 1.6;
                    let a1 = ((s + 1) as f32 / 10.0) * PI * 2.0 + now_t * 1.6;
                    sink.push_line(
                        [cx + a0.cos() * ring_r, 0.06, cz + a0.sin() * ring_r],
                        [cx + a1.cos() * ring_r, 0.06, cz + a1.sin() * ring_r],
                        ring_mat,
                        now_t * 2.0 + s as f32 * 0.2,
                    );
                }
            }
        }

        // 3. Living Program Creatures: 4 Animated Iridescent Crystal Dragonflies
        //    (barbatos, modesty-serve, onyx-stream, rustc) banking between canopy trees
        for d in 0..4 {
            let phase = now_t * (0.75 + d as f32 * 0.14) + d as f32 * 1.57;
            let orbit_r = 1.65 + (d % 2) as f32 * 0.85;
            let dx = phase.cos() * orbit_r;
            let dz = (phase * 1.3).sin() * (orbit_r * 0.72);
            let dy = 1.25 + (now_t * 2.4 + d as f32).sin() * 0.22;
            let heading = (-phase.sin() * orbit_r).atan2((phase * 1.3).cos() * orbit_r * 0.72 * 1.3);
            let ch = heading.cos();
            let sh = heading.sin();

            // Slender faceted iridescent thorax + tail (mat 9)
            push_octa(sink, [dx, dy, dz], 0.055, 0.04, 0.14, 9);
            let tail_tip = [dx - sh * 0.32, dy - 0.02, dz - ch * 0.32];
            sink.push_line([dx, dy, dz], tail_tip, 9, now_t * 3.0 + d as f32);

            // Flapping translucent emerald crystal wings (mat 7)
            let flap = (now_t * 26.0 + d as f32 * 2.1).sin() * 0.11;
            let wx = ch * 0.24;
            let wz = -sh * 0.24;
            let fwd_x = sh * 0.07;
            let fwd_z = ch * 0.07;
            let center = [dx, dy + 0.02, dz];
            let l_tip = [dx - wx, dy + 0.04 + flap, dz - wz];
            let r_tip = [dx + wx, dy + 0.04 + flap, dz + wz];
            let l_back = [dx - wx * 0.8 - fwd_x, dy + 0.02 - flap * 0.6, dz - wz * 0.8 - fwd_z];
            let r_back = [dx + wx * 0.8 - fwd_x, dy + 0.02 - flap * 0.6, dz + wz * 0.8 - fwd_z];
            sink.push_tri(center, l_tip, l_back, 7);
            sink.push_tri(center, r_back, r_tip, 7);
        }

        // 4. Bioluminescent Mushroom Clusters & Crystal Ferns along the forest floor
        let flora: [[f32; 3]; 10] = [
            [-2.8, 0.0, 1.5], [2.7, 0.0, 1.4], [-2.5, 0.0, -1.8], [2.6, 0.0, -1.7],
            [-0.9, 0.0, 1.9], [1.1, 0.0, 1.8], [-1.7, 0.0, 0.3], [1.7, 0.0, -0.3],
            [0.0, 0.0, -2.5], [0.4, 0.0, 2.3],
        ];
        for (i, &[fx, _, fz]) in flora.iter().enumerate() {
            // Bioluminescent mushroom (obsidian stem mat 6 + glowing cap mat 8)
            let sh = 0.14 + (i % 3) as f32 * 0.05;
            push_octa(sink, [fx, sh * 0.5, fz], 0.03, sh * 0.5, 0.03, 6);
            push_octa(sink, [fx, sh + 0.04, fz], 0.11, 0.055, 0.11, 8);
            // Companion crystal fern fronds (mat 7)
            for k in 0..3 {
                let ang = k as f32 * 2.094 + i as f32;
                let base = [fx + 0.16, 0.0, fz - 0.12];
                let tip = [base[0] + ang.cos() * 0.26, 0.18, base[2] + ang.sin() * 0.26];
                let side = [base[0] + (ang + 0.5).cos() * 0.12, 0.08, base[2] + (ang + 0.5).sin() * 0.12];
                sink.push_tri(base, side, tip, 7);
            }
        }

        // 5. Devices as Ancient Braided Obsidian Root-Arch Burrows (onyx-linux, winhost, userb)
        for (idx, h) in self.hosts.iter().enumerate() {
            let vein_mat: u8 = if h.is_ssh { 4 } else { 8 };
            let cx = h.pos[0];
            let cz = h.pos[2];
            let tile_r = 0.64;

            // Dark obsidian burrow threshold pad (mat 6)
            let q0 = [cx - tile_r, 0.01, cz - tile_r];
            let q1 = [cx + tile_r, 0.01, cz - tile_r];
            let q2 = [cx + tile_r, 0.01, cz + tile_r];
            let q3 = [cx - tile_r, 0.01, cz + tile_r];
            sink.push_tri(q0, q1, q2, 6);
            sink.push_tri(q0, q2, q3, 6);
            sink.push_line(q0, q1, vein_mat, now_t);
            sink.push_line(q1, q2, vein_mat, now_t + 0.2);
            sink.push_line(q2, q3, vein_mat, now_t + 0.4);
            sink.push_line(q3, q0, vein_mat, now_t + 0.6);

            // Braided obsidian root-arch segments (solid faceted arch mat 6 + bioluminescent veins)
            let segs = 10;
            let arch_r = 0.58;
            let arch_thick = 0.09;
            for s in 0..segs {
                let a0 = (s as f32 / segs as f32) * PI;
                let a1 = ((s + 1) as f32 / segs as f32) * PI;
                let p0 = [cx + a0.cos() * arch_r, 0.04 + a0.sin() * arch_r, cz];
                let p1 = [cx + a1.cos() * arch_r, 0.04 + a1.sin() * arch_r, cz];
                let p0_in = [cx + a0.cos() * (arch_r - arch_thick), 0.04 + a0.sin() * (arch_r - arch_thick), cz + 0.06];
                let p1_in = [cx + a1.cos() * (arch_r - arch_thick), 0.04 + a1.sin() * (arch_r - arch_thick), cz + 0.06];
                sink.push_tri(p0, p1, p1_in, 6);
                sink.push_tri(p0, p1_in, p0_in, 6);
                sink.push_line(p0, p1, vein_mat, now_t + idx as f32 * 0.5 + s as f32 * 0.12);
            }
        }

        // 6. User Totem: Warm Golden-Amber Floating Lantern Crystal above the home clearing
        let totem_y = 1.68 + (now_t * 1.8).sin() * 0.08;
        push_octa(sink, [0.0, totem_y, 0.0], 0.16, 0.26, 0.16, 4);
        for s in 0..8 {
            let a0 = (s as f32 / 8.0) * PI * 2.0 + now_t * 0.9;
            let a1 = ((s + 1) as f32 / 8.0) * PI * 2.0 + now_t * 0.9;
            sink.push_line(
                [a0.cos() * 0.30, totem_y, a0.sin() * 0.30],
                [a1.cos() * 0.30, totem_y, a1.sin() * 0.30],
                4,
                now_t + s as f32 * 0.25,
            );
        }

        // 7. Drifting Golden/Emerald Firefly & Pollen Sparks rising through the canopy
        for f in 0..16 {
            let ff = f as f32;
            let fx = (ff * 2.37 + now_t * 0.35).sin() * 3.1;
            let fz = (ff * 1.91 + now_t * 0.28).cos() * 2.5;
            let fy = ((now_t * 0.32 + ff * 0.43) % 2.1) + 0.15;
            let mat: u8 = if f % 2 == 0 { 4 } else { 7 };
            sink.push_line([fx, fy, fz], [fx, fy + 0.06, fz], mat, now_t * 2.0 + ff);
        }

        // 8. Connecting bioluminescent root filaments from active mice to their target file/host
        for m in &self.mice {
            let mat: u8 = match m.role_mat {
                4 => 4,
                5 => 8,
                _ => 7,
            };
            let from = [m.pos[0], m.pos[1] + 0.18, m.pos[2]];
            let to = [m.target_pos[0], 0.30, m.target_pos[2]];
            sink.push_line(from, to, mat, now_t * 1.5);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_world_populates_and_cycles_pov() {
        let mut w = SwarmWorld::new_demo();
        assert_eq!(w.mice.len(), 4);
        assert_eq!(w.files.len(), 6);
        assert_eq!(w.hosts.len(), 3);
        assert!(w.pov_camera().is_none());

        for idx in 0..4 {
            w.cycle_pov();
            assert_eq!(w.pov_mouse_idx, Some(idx));
            assert!(w.pov_camera().is_some());
        }
        w.cycle_pov();
        assert_eq!(w.pov_mouse_idx, None);
    }

    #[test]
    fn demo_world_updates_and_builds_props() {
        let mut w = SwarmWorld::new_demo();
        for step in 0..20 {
            w.update(0.05, step as f32 * 0.05);
        }
        let mut tris = Vec::new();
        let mut lines = Vec::new();
        let mut sink = GeometrySink {
            tri_buf: &mut tris,
            tri_count: 0,
            max_tris: crate::props::MAX_PROP_TRIS,
            line_buf: &mut lines,
            line_count: 0,
            max_lines: crate::props::MAX_EXTRA_LINES,
        };
        w.build_props(&mut sink, 1.0);
        assert!(sink.tri_count > 0);
        assert!(sink.line_count > 0);
    }
}
