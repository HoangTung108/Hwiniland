//! Graphics devices: D3D11 on the low-power (integrated) GPU, Direct2D,
//! DirectWrite, and the Windows compositor with its D2D interop device.

use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::UI::Composition::{CompositionDrawingSurface, CompositionGraphicsDevice, Compositor};
use windows::Win32::Graphics::Direct2D::{D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1CreateFactory, ID2D1Device, ID2D1Factory1};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device};
use windows::Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_GPU_PREFERENCE_MINIMUM_POWER, IDXGIAdapter1, IDXGIDevice, IDXGIFactory6};
use windows::Win32::System::WinRT::Composition::ICompositorInterop;
use windows::core::{Interface, Result};

#[derive(Clone)]
pub struct RenderDevice {
    pub d3d: ID3D11Device,
    pub d2d_factory: ID2D1Factory1,
    pub d2d: ID2D1Device,
    pub dwrite: IDWriteFactory,
    pub compositor: Compositor,
    pub graphics: CompositionGraphicsDevice,
}

impl RenderDevice {
    /// Needs a DispatcherQueue on the current thread (created in `main`).
    pub fn new() -> Result<Self> {
        unsafe {
            // Integrated GPU first, so the NVIDIA GPU can stay asleep.
            let adapter = CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0))
                .and_then(|factory| factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(0, DXGI_GPU_PREFERENCE_MINIMUM_POWER));
            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_0];
            let mut d3d = None;
            if let Ok(adapter) = adapter {
                let _ = D3D11CreateDevice(&adapter, D3D_DRIVER_TYPE_UNKNOWN, Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT, Some(&levels), D3D11_SDK_VERSION, Some(&mut d3d), None, None);
            }
            if d3d.is_none() {
                let _ = D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT, Some(&levels[1..]), D3D11_SDK_VERSION, Some(&mut d3d), None, None);
            }
            if d3d.is_none() {
                D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT, Some(&levels[1..]), D3D11_SDK_VERSION, Some(&mut d3d), None, None)?;
            }
            let d3d: ID3D11Device = d3d.ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))?;

            let d2d_factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dxgi_device: IDXGIDevice = d3d.cast()?;
            let d2d = d2d_factory.CreateDevice(&dxgi_device)?;
            d2d.SetMaximumTextureMemory(4 * 1024 * 1024);
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let compositor = Compositor::new()?;
            let interop: ICompositorInterop = compositor.cast()?;
            let graphics = interop.CreateGraphicsDevice(&d2d)?;

            Ok(Self { d3d, d2d_factory, d2d, dwrite, compositor, graphics })
        }
    }

    /// A premultiplied BGRA surface for D2D drawing, in physical pixels.
    pub fn create_surface(&self, w: f32, h: f32) -> Result<CompositionDrawingSurface> {
        self.graphics.CreateDrawingSurface(
            windows::Foundation::Size { Width: w.max(1.0), Height: h.max(1.0) },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )
    }
}
