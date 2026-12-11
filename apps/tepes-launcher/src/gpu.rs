//! The window's drawing: a D3D12 device, a flip-model swap chain, and `larp_imgui::Ui` (the in-game menu's own
//! drawing) recording into each back buffer over a cleared backdrop. One frame in flight: each frame waits for the
//! card, which for a launcher's few frames costs nothing.

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::{Interface, Result};

const BUFFERS: u32 = 2;
pub const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;

pub struct Gpu {
    // The drawing first: it is dropped before the device it was made on.
    ui: larp_imgui::Ui,
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    swap: IDXGISwapChain3,
    rtv: ID3D12DescriptorHeap,
    rtv_step: usize,
    buffers: Vec<ID3D12Resource>,
    alloc: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    fence_value: u64,
    event: HANDLE,
    pub width: u32,
    pub height: u32,
}

fn transition(resource: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer; the barrier never releases it.
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

impl Gpu {
    pub fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self> {
        unsafe {
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device)?;
            let device = device.ok_or_else(windows::core::Error::empty)?;
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })?;
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width.max(1),
                Height: height.max(1),
                Format: FORMAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: BUFFERS,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_UNSPECIFIED,
                ..Default::default()
            };
            let swap: IDXGISwapChain1 = factory.CreateSwapChainForHwnd(&queue, hwnd, &desc, None, None)?;
            let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
            let swap: IDXGISwapChain3 = swap.cast()?;
            let rtv: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: BUFFERS,
                ..Default::default()
            })?;
            let rtv_step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)?;
            list.Close()?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;
            // SAFETY: the device lives in `Gpu` beside the drawing, which is dropped first.
            let ui = larp_imgui::Ui::new(device.as_raw(), BUFFERS).ok_or_else(windows::core::Error::empty)?;
            let mut gpu = Self {
                ui,
                device,
                queue,
                swap,
                rtv,
                rtv_step,
                buffers: Vec::new(),
                alloc,
                list,
                fence,
                fence_value: 0,
                event,
                width: width.max(1),
                height: height.max(1),
            };
            gpu.views()?;
            Ok(gpu)
        }
    }

    fn views(&mut self) -> Result<()> {
        self.buffers.clear();
        unsafe {
            let start = self.rtv.GetCPUDescriptorHandleForHeapStart();
            for i in 0..BUFFERS {
                let b: ID3D12Resource = self.swap.GetBuffer(i)?;
                let h = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + i as usize * self.rtv_step };
                self.device.CreateRenderTargetView(&b, None, h);
                self.buffers.push(b);
            }
        }
        Ok(())
    }

    fn wait(&mut self) -> Result<()> {
        self.fence_value += 1;
        unsafe {
            self.queue.Signal(&self.fence, self.fence_value)?;
            if self.fence.GetCompletedValue() < self.fence_value {
                self.fence.SetEventOnCompletion(self.fence_value, self.event)?;
                WaitForSingleObject(self.event, INFINITE);
            }
        }
        Ok(())
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        let (width, height) = (width.max(1), height.max(1));
        if (width, height) == (self.width, self.height) {
            return Ok(());
        }
        self.wait()?;
        self.buffers.clear();
        unsafe { self.swap.ResizeBuffers(0, width, height, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))? };
        self.width = width;
        self.height = height;
        self.views()
    }

    /// Draws `menu` with `keys` at `scale` over `backdrop` (RGBA, 0..1) and presents it, waiting for the screen's
    /// refresh.
    pub fn draw(
        &mut self,
        menu: &larp_imgui::MenuView,
        keys: &larp_imgui::Keys,
        scale: f32,
        now: f64,
        backdrop: [f32; 4],
    ) -> Result<()> {
        self.ui.frame_keyed(Some(menu), Some(keys), None, self.width, self.height, scale, now, FORMAT.0 as u32);
        unsafe {
            let i = self.swap.GetCurrentBackBufferIndex() as usize;
            let back = self.buffers[i].clone();
            let h = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.rtv.GetCPUDescriptorHandleForHeapStart().ptr + i * self.rtv_step };
            self.alloc.Reset()?;
            self.list.Reset(&self.alloc, None)?;
            self.list.ResourceBarrier(&[transition(&back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
            self.list.ClearRenderTargetView(h, &backdrop, None);
            // SAFETY: the list is open; the back buffer is a render target of the frame's size and format.
            self.ui.record(self.list.as_raw(), back.as_raw());
            self.list.ResourceBarrier(&[transition(&back, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PRESENT)]);
            self.list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(self.list.cast()?)]);
            self.swap.Present(1, DXGI_PRESENT(0)).ok()?;
        }
        self.wait()
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        let _ = self.wait();
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}
