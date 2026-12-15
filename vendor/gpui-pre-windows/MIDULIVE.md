Based on gpui-pre-windows 0.3.12 (Zed d2a4fb6, Apache-2.0). Changes for Midulive:

- `src/directx_renderer.rs` (debug builds only): resolve `shaders.hlsl`
  from `$GPUI_SHADERS_HLSL`, then `<exe_dir>/src/shaders.hlsl`, then
  `<exe_dir>/shaders.hlsl`, instead of only the compile-time
  `CARGO_MANIFEST_DIR` path — which does not exist on the machine running
  a cross-compiled binary (`os error 3` creating render pipelines).
- `src/directx_devices.rs`: when creating the D3D11 device with
  `D3D11_CREATE_DEVICE_DEBUG` fails (e.g. `0x887A002D`
  DXGI_ERROR_SDK_COMPONENT_MISSING on machines without the DirectX debug
  layer / Graphics Tools SDK component, even though
  `DXGIGetDebugInterface1` reported it available), retry once without the
  DEBUG flag instead of giving up on the adapter. Without this the app
  exits immediately on such machines in debug builds.
