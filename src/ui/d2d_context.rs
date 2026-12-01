use windows::core::{Interface, Result, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_RANGE, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, DXGI_PRESENT,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

pub fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: (r as f32) / 255.0,
        g: (g as f32) / 255.0,
        b: (b as f32) / 255.0,
        a,
    }
}

pub struct TextStyles {
    pub header: IDWriteTextFormat,
    pub row_main: IDWriteTextFormat,
    pub row_bold: IDWriteTextFormat,
    pub row_nick: IDWriteTextFormat,
    pub metric_val: IDWriteTextFormat,
    pub metric_lbl: IDWriteTextFormat,
    pub badge: IDWriteTextFormat,
    pub badge_sm: IDWriteTextFormat,
    pub small: IDWriteTextFormat,
    pub body_wrap: IDWriteTextFormat,
    cached_scale_key: u32,
}

impl TextStyles {
    pub fn new(dwrite: &IDWriteFactory, scale: f32) -> Result<Self> {
        let font_ui: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
        let locale: Vec<u16> = "ru-RU\0".encode_utf16().collect();

        let make = |size: f32, weight, wrap: bool| -> Result<IDWriteTextFormat> {
            unsafe {
                let fmt = dwrite.CreateTextFormat(
                    PCWSTR(font_ui.as_ptr()),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size * scale,
                    PCWSTR(locale.as_ptr()),
                )?;
                fmt.SetWordWrapping(if wrap {
                    DWRITE_WORD_WRAPPING_WRAP
                } else {
                    DWRITE_WORD_WRAPPING_NO_WRAP
                })?;
                if !wrap {
                    fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    // Native pixel-accurate `text-overflow: ellipsis` for all single-line text!
                    if let Ok(ellipsis_sign) = dwrite.CreateEllipsisTrimmingSign(&fmt) {
                        let trimming = DWRITE_TRIMMING {
                            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                            delimiter: 0,
                            delimiterCount: 0,
                        };
                        let _ = fmt.SetTrimming(&trimming, &ellipsis_sign);
                    }
                }
                Ok(fmt)
            }
        };

        Ok(Self {
            header: make(11.0, DWRITE_FONT_WEIGHT_BOLD, false)?,
            row_main: make(12.2, DWRITE_FONT_WEIGHT_MEDIUM, false)?,
            row_bold: make(12.2, DWRITE_FONT_WEIGHT_BOLD, false)?,
            row_nick: make(11.0, DWRITE_FONT_WEIGHT_REGULAR, false)?,
            metric_val: make(15.0, DWRITE_FONT_WEIGHT_BOLD, false)?,
            metric_lbl: make(9.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, false)?,
            badge: make(9.5, DWRITE_FONT_WEIGHT_BOLD, false)?,
            badge_sm: make(8.6, DWRITE_FONT_WEIGHT_BOLD, false)?,
            small: make(11.0, DWRITE_FONT_WEIGHT_REGULAR, false)?,
            body_wrap: make(11.5, DWRITE_FONT_WEIGHT_REGULAR, true)?,
            cached_scale_key: (scale * 100.0).round() as u32,
        })
    }
}

pub struct D2DRenderer {
    _d3d_device: ID3D11Device,
    _d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    pub dc: ID2D1DeviceContext,
    swap_chain: IDXGISwapChain1,
    _dcomp_device: IDCompositionDevice,
    _dcomp_target: IDCompositionTarget,
    _dcomp_visual: IDCompositionVisual,
    dwrite: IDWriteFactory,
    pub brush: ID2D1SolidColorBrush,
    pub styles: TextStyles,
    pub width: u32,
    pub height: u32,
}

impl D2DRenderer {
    pub fn new(hwnd: HWND, width: u32, height: u32, initial_scale: f32) -> Result<Self> {
        let w = width.max(64);
        let h = height.max(64);

        unsafe {
            let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            let mut d3d_device: Option<ID3D11Device> = None;

            let hr = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut d3d_device),
                None,
                None,
            );

            if hr.is_err() {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    None,
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&feature_levels),
                    D3D11_SDK_VERSION,
                    Some(&mut d3d_device),
                    None,
                    None,
                )?;
            }

            let d3d_device = d3d_device.unwrap();
            let dxgi_device: IDXGIDevice = d3d_device.cast()?;
            let dxgi_adapter = dxgi_device.GetAdapter()?;
            let dxgi_factory: IDXGIFactory2 = dxgi_adapter.GetParent()?;

            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d_device: ID2D1Device = d2d_factory.CreateDevice(&dxgi_device)?;
            let dc: ID2D1DeviceContext =
                d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

            let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };

            let swap_chain =
                dxgi_factory.CreateSwapChainForComposition(&dxgi_device, &sc_desc, None)?;

            let dcomp_device: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)?;
            let dcomp_target = dcomp_device.CreateTargetForHwnd(hwnd, true)?;
            let dcomp_visual = dcomp_device.CreateVisual()?;
            dcomp_visual.SetContent(&swap_chain)?;
            dcomp_target.SetRoot(&dcomp_visual)?;
            dcomp_device.Commit()?;

            bind_swapchain_target(&dc, &swap_chain)?;

            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let styles = TextStyles::new(&dwrite, initial_scale)?;
            let brush = dc.CreateSolidColorBrush(&rgba(255, 255, 255, 1.0), None)?;

            Ok(Self {
                _d3d_device: d3d_device,
                _d2d_factory: d2d_factory,
                _d2d_device: d2d_device,
                dc,
                swap_chain,
                _dcomp_device: dcomp_device,
                _dcomp_target: dcomp_target,
                _dcomp_visual: dcomp_visual,
                dwrite,
                brush,
                styles,
                width: w,
                height: h,
            })
        }
    }

    pub fn ensure_scale(&mut self, scale: f32) {
        let key = ((scale * 20.0).round() as u32) * 5; // 5% quantization prevents recreating COM fonts on sub-pixel drag
        if self.styles.cached_scale_key != key {
            if let Ok(mut new_styles) = TextStyles::new(&self.dwrite, scale) {
                new_styles.cached_scale_key = key;
                self.styles = new_styles;
            }
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        let w = width.max(64);
        let h = height.max(64);
        if w == self.width && h == self.height {
            return Ok(());
        }
        unsafe {
            self.dc.SetTarget(None);
            self.swap_chain
                .ResizeBuffers(2, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))?;
            bind_swapchain_target(&self.dc, &self.swap_chain)?;
            self.width = w;
            self.height = h;
        }
        Ok(())
    }

    pub fn begin_frame(&self) {
        unsafe {
            self.dc.BeginDraw();
            self.dc.Clear(Some(&rgba(0, 0, 0, 0.0)));
        }
    }

    pub fn end_frame(&self) -> Result<()> {
        unsafe {
            self.dc.EndDraw(None, None)?;
            self.swap_chain.Present(0, DXGI_PRESENT(0)).ok()?;
        }
        Ok(())
    }

    pub fn fill_round_rect(&self, rect: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F) {
        if color.a <= 0.004 {
            return;
        }
        unsafe {
            self.brush.SetColor(&color);
            let rr = D2D1_ROUNDED_RECT {
                rect,
                radiusX: radius,
                radiusY: radius,
            };
            self.dc.FillRoundedRectangle(&rr, &self.brush);
        }
    }

    pub fn stroke_round_rect(
        &self,
        rect: D2D_RECT_F,
        radius: f32,
        stroke_w: f32,
        color: D2D1_COLOR_F,
    ) {
        if color.a <= 0.004 {
            return;
        }
        unsafe {
            self.brush.SetColor(&color);
            let rr = D2D1_ROUNDED_RECT {
                rect,
                radiusX: radius,
                radiusY: radius,
            };
            self.dc
                .DrawRoundedRectangle(&rr, &self.brush, stroke_w, None);
        }
    }

    pub fn draw_line(
        &self,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        stroke_w: f32,
        color: D2D1_COLOR_F,
    ) {
        unsafe {
            self.brush.SetColor(&color);
            self.dc.DrawLine(
                D2D_POINT_2F { x: x1, y: y1 },
                D2D_POINT_2F { x: x2, y: y2 },
                &self.brush,
                stroke_w,
                None,
            );
        }
    }

    pub fn push_clip(&self, rect: D2D_RECT_F) {
        unsafe {
            self.dc
                .PushAxisAlignedClip(&rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
    }

    pub fn pop_clip(&self) {
        unsafe {
            self.dc.PopAxisAlignedClip();
        }
    }

    pub fn draw_text_shadowed(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        rect: D2D_RECT_F,
        color: D2D1_COLOR_F,
        align: i32,
    ) {
        self.draw_text_styled(text, fmt, rect, color, align, false);
    }

    /// Shapes `text` ONCE via `IDWriteTextLayout` and renders a crisp dark outline + drop shadow
    /// for 100% legibility on pure transparent backgrounds over bright snow/clouds, plus optional native strikethrough.
    pub fn draw_text_styled(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        rect: D2D_RECT_F,
        color: D2D1_COLOR_F,
        align: i32, // 0 = left, 1 = right, 2 = center
        strikethrough: bool,
    ) {
        if text.is_empty() {
            return;
        }
        let max_w = (rect.right - rect.left).max(4.0);
        let max_h = (rect.bottom - rect.top).max(4.0);
        let utf16: Vec<u16> = text.encode_utf16().collect();

        unsafe {
            let Ok(layout) = self.dwrite.CreateTextLayout(&utf16, fmt, max_w, max_h) else {
                return;
            };

            let dwrite_align = match align {
                1 => DWRITE_TEXT_ALIGNMENT_TRAILING,
                2 => DWRITE_TEXT_ALIGNMENT_CENTER,
                _ => DWRITE_TEXT_ALIGNMENT_LEADING,
            };
            let _ = layout.SetTextAlignment(dwrite_align);

            if strikethrough {
                let _ = layout.SetStrikethrough(
                    true,
                    DWRITE_TEXT_RANGE {
                        startPosition: 0,
                        length: utf16.len() as u32,
                    },
                );
            }

            let opts = D2D1_DRAW_TEXT_OPTIONS_CLIP;
            let outline_alpha = (color.a * 0.90).min(0.95);
            let outline_col = rgba(4, 6, 10, outline_alpha);
            self.brush.SetColor(&outline_col);

            // Crisp 360-degree dark contour + subtle drop shadow so frameless text pops over white snow & bright sky
            for &(dx, dy) in &[
                (-0.85f32, 0.0f32),
                (0.85, 0.0),
                (0.0, -0.85),
                (0.0, 0.85),
                (1.15, 1.45),
            ] {
                self.dc.DrawTextLayout(
                    D2D_POINT_2F {
                        x: rect.left + dx,
                        y: rect.top + dy,
                    },
                    &layout,
                    &self.brush,
                    opts,
                );
            }

            self.brush.SetColor(&color);
            self.dc.DrawTextLayout(
                D2D_POINT_2F {
                    x: rect.left,
                    y: rect.top,
                },
                &layout,
                &self.brush,
                opts,
            );
        }
    }
}

unsafe fn bind_swapchain_target(dc: &ID2D1DeviceContext, swap_chain: &IDXGISwapChain1) -> Result<()> {
    let surface: IDXGISurface = swap_chain.GetBuffer(0)?;
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
        ..Default::default()
    };
    let bmp: ID2D1Bitmap1 = dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
    dc.SetTarget(&bmp);
    Ok(())
}
