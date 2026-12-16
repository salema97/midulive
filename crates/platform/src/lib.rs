// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Capa segura sobre las APIs de Windows que usa Midulive (fork solo-Windows).
//!
//! Todo el código `unsafe` del proyecto vive en este crate: llamadas a
//! Media Foundation (captura de dispositivos y de ficheros, codificadores
//! H.264/HEVC/AAC), DXGI (duplicación de escritorio), Graphics Capture,
//! WASAPI (micrófono y audio del sistema), WebView2 y el hook global de
//! ratón. La aplicación (`midulive`) declara `#![forbid(unsafe_code)]` y
//! sólo usa estas APIs seguras.
//!
//! Cada función pública es segura con cualquier argumento: los requisitos
//! de cada llamada se comprueban o se garantizan aquí, y cada bloque
//! `unsafe` explica por qué es correcto. La lectura de memoria de otros
//! procesos no existe: los frames llegan como texturas propias copiadas a
//! buffers CPU (`cv::PixelBuffer`).

#![deny(unsafe_op_in_unsafe_fn)]

/// Codificador AAC (Media Foundation).
pub mod aac;
/// Captura del sistema: duplicación DXGI, ventana (Graphics Capture),
/// cámara/micrófono/fichero (Media Foundation) y audio WASAPI.
pub mod capture;
/// Color y enumeración de pantallas (lectura pura + DXGI).
pub mod cg;
/// Buffers de frame en CPU (`PixelBuffer`/`BufferPool`).
pub mod cv;
/// Operaciones de archivo que `std` no ofrece.
pub mod fs;
/// Botones extra del ratón capturados en todo el sistema (hook global).
pub mod input;
/// Información y ajustes del proceso.
pub mod process;
/// Codificador de vídeo (Media Foundation: H.264/HEVC, software o hardware).
pub mod vt;
/// Fuente web con WebView2 fuera de pantalla.
pub mod web;
