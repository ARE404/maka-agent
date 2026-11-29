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

use nsh_core::{
    Size,
    element::Instance,
    platform::{Environment, Idiom, Os},
    prelude::px,
};
use nsh_testing::Headless;

#[nsh_core::element::class]
struct ChannelHost;
#[nsh_core::element::class]
impl ChannelHost {
    #[getter]
    pub fn system_locale(&self) -> String {
        "en".into()
    }
}

fn start(idiom: Idiom) -> Headless {
    let mut registry = crate::bindings::ui_registry();
    registry.value("host", || Instance::new(ChannelHost));
    let sets = vec![nsh_base::registry(), registry];
    let bundle = nsh_bundler::bundle(&nsh_bundler::BundleOptions {
        entry: std::path::Path::new("tests/fixtures/channel-settings.tsx")
            .canonicalize()
            .unwrap(),
        minify: false,
        split: false,
        ui_sets: sets
            .iter()
            .flat_map(nsh_core::element::Registry::sets)
            .map(Into::into)
            .collect(),
        asset_root_from: Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")),
        ..Default::default()
    })
    .unwrap();
    Headless::start(nsh_engine::EngineConfig {
        viewport: Size::new(px(700.0), px(1600.0)),
        environment: Environment {
            os: Os::MacOs,
            idiom,
            ..Environment::default()
        },
        ui_sets: sets,
        ..nsh_engine::EngineConfig::new(nsh_engine::Bundle::source(bundle.code))
    })
    .unwrap()
}

#[test]
fn channel_settings_pairing_and_write_only_credentials_on_desktop_and_terminal() {
    for idiom in [Idiom::Desktop, Idiom::Terminal] {
        let mut app = start(idiom);
        for provider in ["Telegram", "Discord", "QQ", "WeChat"] {
            app.wait_for(&format!("text:{provider}")).unwrap();
        }
        app.press("label:Edit 00000000-0000-4000-8000-000000000002")
            .unwrap();
        app.wait_for("text:Synthetic localhost bot").unwrap();
        app.wait_for("text:Credentials stored").unwrap();
        assert!(!app.screen().shows("Bot token"));
        app.press("role:button[Approve owner]").unwrap();
        app.wait_for("text:Owner approved").unwrap();
        app.press("role:button[Revoke owner]").unwrap();
        app.wait_for("text:Owner revoked").unwrap();
        app.press("label:Credential action").unwrap();
        app.press("role:button[Replace credentials]").unwrap();
        app.wait_for("label:Bot token").unwrap();
        assert_eq!(
            app.screen().input_text("label:Bot token").unwrap(),
            Some("")
        );
        app.type_text("label:Bot token", "synthetic-localhost-secret")
            .unwrap();
        app.press("label:Save channel account").unwrap();
        app.wait_for("text:Saved with separate write-only credential")
            .unwrap();
        app.wait_for("text:Channel accounts").unwrap();
        assert!(!app.screen().shows("synthetic-localhost-secret"));
    }
}

#[test]
fn channel_settings_validate_installations_and_translate_the_native_form() {
    let mut app = start(Idiom::Desktop);
    app.wait_for("text:Telegram").unwrap();
    app.press("id:new").unwrap();
    app.press("label:Save channel account").unwrap();
    app.wait_for("text:Select an existing bot installation.")
        .unwrap();
    app.press("id:zh").unwrap();
    app.wait_for("text:凭据操作").unwrap();
    app.press("id:tw").unwrap();
    app.wait_for("text:憑證操作").unwrap();
}
