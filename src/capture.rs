//! All D3D objects stay on the capture thread. Only desktop damage intersects
//! staging copies. Mouse-only presents do not touch CPU pixels.
use crate::geometry::{Area, coalesce};
use anyhow::{Result, bail, ensure};
use windows::{
    Win32::{
        Foundation::{HMODULE, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
    },
    core::Interface,
};

pub struct Capture {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    dupe: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    pub area: Area,
    first: bool,
    pub pixels: Vec<u8>,
    pub changes: Vec<Area>,
}

impl Capture {
    pub fn new() -> Result<Self> {
        unsafe {
            let (mut device, mut ctx) = (None, None);
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )?;
            let device = device.ok_or_else(|| anyhow::anyhow!("D3D 设备不可用"))?;
            let ctx = ctx.ok_or_else(|| anyhow::anyhow!("D3D 上下文不可用"))?;
            let adapter = device.cast::<IDXGIDevice>()?.GetAdapter()?;
            for i in 0..32 {
                let Ok(output) = adapter.EnumOutputs(i) else {
                    break;
                };
                let desc = output.GetDesc()?;
                let area = Area::from(desc.DesktopCoordinates);
                if !desc.AttachedToDesktop.as_bool() || area.x != 0 || area.y != 0 {
                    continue;
                }
                ensure!(
                    desc.Rotation == DXGI_MODE_ROTATION_IDENTITY,
                    "请选择未旋转的主显示器"
                );
                let dupe = output.cast::<IDXGIOutput1>()?.DuplicateOutput(&device)?;
                let spec = D3D11_TEXTURE2D_DESC {
                    Width: area.width(),
                    Height: area.height(),
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    ..Default::default()
                };
                let mut staging = None;
                device.CreateTexture2D(&spec, None, Some(&mut staging))?;
                let staging = staging.ok_or_else(|| anyhow::anyhow!("无法创建暂存纹理"))?;
                return Ok(Self {
                    device,
                    ctx,
                    dupe,
                    staging,
                    area,
                    first: true,
                    pixels: vec![0; area.pixels() as usize * 4],
                    changes: Vec::new(),
                });
            }
        }
        bail!("主显示器不在默认 GPU 上")
    }

    pub fn update(&mut self) -> Result<bool> {
        self.changes.clear();
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut surface = None;
        if let Err(e) = unsafe { self.dupe.AcquireNextFrame(16, &mut info, &mut surface) } {
            if e.code() == DXGI_ERROR_WAIT_TIMEOUT {
                return Ok(false);
            }
            return Err(e.into());
        }
        // Release on all HRESULT paths, including a pointer-only event.
        let result = self.copy(&info, surface);
        unsafe { self.dupe.ReleaseFrame()? };
        result
    }

    fn copy(
        &mut self,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        surface: Option<IDXGIResource>,
    ) -> Result<bool> {
        if !self.first && info.LastPresentTime == 0 {
            return Ok(false);
        }
        let n = info.TotalMetadataBufferSize;
        if !self.first && n > 0 && n < 256 * 1024 {
            let mut used = 0;
            let mut rects = vec![RECT::default(); n as usize / size_of::<RECT>() + 1];
            let mut moves = vec![
                DXGI_OUTDUPL_MOVE_RECT::default();
                n as usize / size_of::<DXGI_OUTDUPL_MOVE_RECT>() + 1
            ];
            unsafe {
                self.dupe
                    .GetFrameDirtyRects(n, rects.as_mut_ptr(), &mut used)?;
                rects.truncate(used as usize / size_of::<RECT>());
                self.dupe
                    .GetFrameMoveRects(n, moves.as_mut_ptr(), &mut used)?;
                moves.truncate(used as usize / size_of::<DXGI_OUTDUPL_MOVE_RECT>());
            }
            for m in moves {
                // The acquired resource is already composed; use its destination
                // and newly exposed source instead of replaying overlapping moves.
                let d = Area::from(m.DestinationRect);
                let p = m.SourcePoint;
                rects.push(m.DestinationRect);
                rects.push(RECT {
                    left: p.x,
                    top: p.y,
                    right: p.x + d.width() as i32,
                    bottom: p.y + d.height() as i32,
                });
            }
            for rect in rects {
                if let Some(a) = self.area.intersect(rect.into()) {
                    coalesce(&mut self.changes, a, 2);
                    if self.changes.len() > 96 {
                        self.changes.clear();
                        break;
                    }
                }
            }
        }
        if self.changes.is_empty() {
            self.changes.push(self.area)
        }
        let resource = surface.ok_or_else(|| anyhow::anyhow!("空桌面纹理"))?;
        let texture = resource.cast::<ID3D11Texture2D>()?;
        unsafe {
            for a in &self.changes {
                let region = D3D11_BOX {
                    left: a.x as u32,
                    top: a.y as u32,
                    right: a.r as u32,
                    bottom: a.b as u32,
                    front: 0,
                    back: 1,
                };
                self.ctx.CopySubresourceRegion(
                    &self.staging,
                    0,
                    region.left,
                    region.top,
                    0,
                    &texture,
                    0,
                    Some(&region),
                );
            }
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let stride = self.area.width() as usize * 4;
            for a in &self.changes {
                for y in a.y as usize..a.b as usize {
                    let x = a.x as usize * 4;
                    let start = y * stride + x;
                    let len = a.width() as usize * 4;
                    let src = map.pData.cast::<u8>().add(y * map.RowPitch as usize + x);
                    self.pixels[start..start + len]
                        .copy_from_slice(std::slice::from_raw_parts(src, len));
                }
            }
            self.ctx.Unmap(&self.staging, 0);
            let reason = self.device.GetDeviceRemovedReason();
            reason?;
        }
        self.first = false;
        Ok(true)
    }
}
