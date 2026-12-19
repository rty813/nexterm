//! One DXGI duplication per attached output, composed in physical desktop
//! coordinates. Any unsupported plane falls back to GDI for the entire desktop.
use anyhow::{ensure, Context, Result};
use windows::{
    core::Interface,
    Win32::{
        Foundation::{HMODULE, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        UI::WindowsAndMessaging::{GetSystemMetrics, SM_CMONITORS},
    },
};

use super::Frame;
use crate::win::Geometry;

pub(super) struct Outputs(Vec<Output>);

struct Output {
    duplication: IDXGIOutputDuplication,
    context: ID3D11DeviceContext,
    staging: ID3D11Texture2D,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    first: bool,
}

impl Outputs {
    pub fn new(desktop: Geometry) -> Result<Self> {
        let single = desktop != Geometry::current()?;
        let mut outputs = Vec::new();
        // SAFETY: all COM objects are created and consumed on one capture
        // thread. No raw device or texture pointer escapes this module.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            for ai in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(ai) else {
                    break;
                };
                for oi in 0.. {
                    let Ok(output) = adapter.EnumOutputs(oi) else {
                        break;
                    };
                    let desc = output.GetDesc()?;
                    if !desc.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let rect = desc.DesktopCoordinates;
                    if single
                        && (rect.left != desktop.x
                            || rect.top != desktop.y
                            || rect.right - rect.left != i32::from(desktop.width)
                            || rect.bottom - rect.top != i32::from(desktop.height))
                    {
                        continue;
                    }
                    ensure!(
                        desc.Rotation == DXGI_MODE_ROTATION_IDENTITY,
                        "rotated monitor needs GDI"
                    );
                    let x = usize::try_from(rect.left - desktop.x)?;
                    let y = usize::try_from(rect.top - desktop.y)?;
                    let width = usize::try_from(rect.right - rect.left)?;
                    let height = usize::try_from(rect.bottom - rect.top)?;
                    ensure!(
                        width > 0
                            && height > 0
                            && x + width <= usize::from(desktop.width)
                            && y + height <= usize::from(desktop.height),
                        "monitor outside desktop"
                    );
                    let (mut device, mut context) = (None, None);
                    let base: IDXGIAdapter = adapter.cast()?;
                    D3D11CreateDevice(
                        &base,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )?;
                    let device = device.context("D3D11 device")?;
                    let context = context.context("D3D11 context")?;
                    let duplication = output.cast::<IDXGIOutput1>()?.DuplicateOutput(&device)?;
                    let texture_desc = D3D11_TEXTURE2D_DESC {
                        Width: width as u32,
                        Height: height as u32,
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
                    device.CreateTexture2D(&texture_desc, None, Some(&mut staging))?;
                    outputs.push(Output {
                        duplication,
                        context,
                        staging: staging.context("staging texture")?,
                        x,
                        y,
                        width,
                        height,
                        first: true,
                    });
                }
            }
            ensure!(
                !outputs.is_empty()
                    && outputs.len()
                        == if single {
                            1
                        } else {
                            GetSystemMetrics(SM_CMONITORS) as usize
                        },
                "not all monitors support desktop duplication"
            );
        }
        Ok(Self(outputs))
    }

    pub fn capture(&mut self, frame: &mut Frame) -> Result<()> {
        for output in &mut self.0 {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            unsafe {
                match output.duplication.AcquireNextFrame(
                    if output.first { 150 } else { 0 },
                    &mut info,
                    &mut resource,
                ) {
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT && !output.first => continue,
                    Err(e) => return Err(e.into()),
                    Ok(()) => {}
                }
                // Release even when a driver supplies an unexpected resource.
                let result = if output.first || info.LastPresentTime != 0 {
                    output.copy(resource, frame, info.TotalMetadataBufferSize)
                } else {
                    Ok(()) // hardware cursor movement only
                };
                output.duplication.ReleaseFrame()?;
                result?;
                output.first = false;
            }
        }
        Ok(())
    }
}

impl Output {
    /// For the small UI edits common in a terminal, avoid downloading a
    /// monitor's worth of unchanged pixels. Copy move destinations from the
    /// final texture, which already contains the composed content. A missing,
    /// large or malformed metadata list always triggers a full refresh.
    fn damage(&self, metadata: u32) -> Option<Vec<RECT>> {
        if self.first || metadata == 0 {
            return None;
        }
        let mut moved = [DXGI_OUTDUPL_MOVE_RECT::default(); 16];
        let mut dirty = [RECT::default(); 32];
        let mut n = 0;
        let mut m = 0;
        // SAFETY: both supplied lengths describe the entire stack buffers,
        // and DXGI reports the actual byte count written on success.
        unsafe {
            self.duplication
                .GetFrameMoveRects(
                    std::mem::size_of_val(&moved) as u32,
                    moved.as_mut_ptr(),
                    &mut n,
                )
                .ok()?;
            self.duplication
                .GetFrameDirtyRects(
                    std::mem::size_of_val(&dirty) as u32,
                    dirty.as_mut_ptr(),
                    &mut m,
                )
                .ok()?;
        }
        let moves = moved.get(..n as usize / std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>())?;
        let changed = dirty.get(..m as usize / std::mem::size_of::<RECT>())?;
        let regions: Vec<_> = moves
            .iter()
            .map(|m| m.DestinationRect)
            .chain(changed.iter().copied())
            .collect();
        if small_damage(self.width, self.height, &regions) {
            Some(regions)
        } else {
            None
        }
    }

    fn copy(
        &self,
        resource: Option<IDXGIResource>,
        frame: &mut Frame,
        metadata: u32,
    ) -> Result<()> {
        unsafe {
            let texture: ID3D11Texture2D = resource.context("desktop texture")?.cast()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            ensure!(
                desc.Width as usize == self.width
                    && desc.Height as usize == self.height
                    && desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM,
                "output changed"
            );
            let regions = self.damage(metadata);
            if let Some(rects) = &regions {
                for r in rects {
                    let area = D3D11_BOX {
                        left: r.left as u32,
                        top: r.top as u32,
                        front: 0,
                        right: r.right as u32,
                        bottom: r.bottom as u32,
                        back: 1,
                    };
                    self.context.CopySubresourceRegion(
                        &self.staging,
                        0,
                        area.left,
                        area.top,
                        0,
                        &texture,
                        0,
                        Some(&area),
                    );
                }
            } else {
                self.context.CopyResource(&self.staging, &texture);
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let pitch = mapped.RowPitch as usize;
            let valid = !mapped.pData.is_null() && pitch >= self.width * 4;
            if valid {
                // SAFETY: texture dimensions match the staging allocation.
                // Each row borrows only initialized BGRA bytes, never padding.
                let ptr = mapped.pData.cast::<u8>();
                let full = [RECT {
                    left: 0,
                    top: 0,
                    right: self.width as i32,
                    bottom: self.height as i32,
                }];
                for r in regions.as_deref().unwrap_or(&full) {
                    let x = r.left as usize;
                    let bytes = (r.right - r.left) as usize * 4;
                    for row in r.top as usize..r.bottom as usize {
                        let pixels =
                            std::slice::from_raw_parts(ptr.add(row * pitch + x * 4), bytes);
                        frame.update_span(self.x + x, self.y + row, pixels);
                    }
                }
            }
            self.context.Unmap(&self.staging, 0);
            ensure!(valid, "invalid DXGI staging map");
        }
        Ok(())
    }
}

fn small_damage(width: usize, height: usize, rects: &[RECT]) -> bool {
    let mut area = 0;
    for rect in rects {
        if rect.left < 0
            || rect.top < 0
            || rect.left >= rect.right
            || rect.top >= rect.bottom
            || rect.right as usize > width
            || rect.bottom as usize > height
        {
            return false;
        }
        area += (rect.right - rect.left) as usize * (rect.bottom - rect.top) as usize;
        if area > width * height / 3 {
            return false;
        }
    }
    area != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_copy_requires_nonempty_in_bounds_regions() {
        let base = RECT {
            left: 28,
            top: 36,
            right: 210,
            bottom: 81,
        };
        assert!(small_damage(1920, 1080, &[base]));
        for bad in [
            RECT { left: -1, ..base },
            RECT {
                bottom: 1081,
                ..base
            },
            RECT { right: 28, ..base },
            RECT { top: 92, ..base },
            RECT {
                right: 1920,
                bottom: 1080,
                ..base
            },
        ] {
            assert!(!small_damage(1920, 1080, &[base, bad]));
        }
        assert!(!small_damage(1920, 1080, &[]));
    }
}
