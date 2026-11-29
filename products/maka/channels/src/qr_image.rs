/*
 * Licensed to the Apache Software Foundation (ASF) under one
 * or more contributor license agreements.  See the NOTICE file
 * distributed with this work for additional information
 * regarding copyright ownership.  The ASF licenses this file
 * to you under the Apache License, Version 2.0 (the
 * "License"); you may not use this file except in compliance
 * with the License.  You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing,
 * software distributed under the License is distributed on an
 * "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY
 * KIND, either express or implied.  See the License for the
 * specific language governing permissions and limitations
 * under the License.
 */

use base64::{Engine, engine::general_purpose::STANDARD};
use qrcode::{Color, QrCode};

use crate::{Error, Result, Secret};

pub fn png_data_uri(content: &Secret) -> Result<String> {
    let payload = content.expose();
    if payload.starts_with("data:") {
        return checked_png(payload);
    }
    if payload.len() > 2048 {
        return Err(Error::Invalid("QR payload too large"));
    }
    let code = QrCode::new(payload.as_bytes())
        .map_err(|_| Error::Protocol("QR payload cannot be encoded"))?;
    let modules = code.width();
    let scale = 6;
    let quiet = 4;
    let width = (modules + quiet * 2) * scale;
    let mut pixels = vec![255; width * width];
    for row in 0..modules {
        for column in 0..modules {
            if code[(column, row)] != Color::Dark {
                continue;
            }
            for offset in 0..scale {
                let start = ((row + quiet) * scale + offset) * width + (column + quiet) * scale;
                pixels[start..start + scale].fill(0);
            }
        }
    }
    encode(
        &pixels,
        width as u32,
        width as u32,
        png::ColorType::Grayscale,
    )
}

fn encode(pixels: &[u8], width: u32, height: u32, color: png::ColorType) -> Result<String> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|_| Error::Protocol("QR PNG encoding failed"))?;
        writer
            .write_image_data(pixels)
            .map_err(|_| Error::Protocol("QR PNG encoding failed"))?;
        writer
            .finish()
            .map_err(|_| Error::Protocol("QR PNG encoding failed"))?;
    }
    Ok(format!("data:image/png;base64,{}", STANDARD.encode(bytes)))
}

fn checked_png(payload: &str) -> Result<String> {
    let encoded = payload
        .strip_prefix("data:image/png;base64,")
        .filter(|value| value.len() <= 512 * 1024)
        .ok_or(Error::Invalid("QR image must be a bounded PNG data URI"))?;
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| Error::Protocol("invalid QR PNG"))?;
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_limits(png::Limits {
        bytes: 8 * 1024 * 1024,
    });
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder
        .read_info()
        .map_err(|_| Error::Protocol("invalid QR PNG"))?;
    let info = reader.info();
    if info.width == 0
        || info.width != info.height
        || info.width > 1024
        || info.animation_control.is_some()
    {
        return Err(Error::Protocol(
            "QR PNG must be a static square up to 1024 pixels",
        ));
    }
    let mut pixels = vec![0; reader.output_buffer_size().ok_or(Error::ResponseTooLarge)?];
    let frame = reader
        .next_frame(&mut pixels)
        .map_err(|_| Error::Protocol("invalid QR PNG"))?;
    encode(
        &pixels[..frame.buffer_size()],
        frame.width,
        frame.height,
        frame.color_type,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_has_integer_modules_and_four_module_quiet_zone() {
        let payload = "https://synthetic.invalid/wechat/enroll?challenge=fixture";
        let image = png_data_uri(&Secret::new(payload).unwrap()).unwrap();
        let bytes = STANDARD
            .decode(image.strip_prefix("data:image/png;base64,").unwrap())
            .unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
            .read_info()
            .unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let frame = reader.next_frame(&mut pixels).unwrap();
        let code = QrCode::new(payload).unwrap();
        let width = (code.width() + 8) * 6;
        assert_eq!((frame.width, frame.height), (width as u32, width as u32));
        for row in 0..width {
            for column in 0..width {
                let module_row = (row / 6).checked_sub(4);
                let module_column = (column / 6).checked_sub(4);
                let dark = match (module_column, module_row) {
                    (Some(column), Some(row)) if column < code.width() && row < code.width() => {
                        code[(column, row)] == Color::Dark
                    }
                    _ => false,
                };
                assert_eq!(pixels[row * width + column], if dark { 0 } else { 255 });
            }
        }
        assert!(
            png_data_uri(&Secret::new(image).unwrap())
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
    }

    #[test]
    fn rejects_active_or_malformed_image_data() {
        for payload in [
            "data:image/svg+xml,<svg/>",
            "data:image/png;base64,bm90IHBuZw==",
        ] {
            assert!(png_data_uri(&Secret::new(payload).unwrap()).is_err());
        }
        assert!(png_data_uri(&Secret::new("x".repeat(2049)).unwrap()).is_err());
    }
}
