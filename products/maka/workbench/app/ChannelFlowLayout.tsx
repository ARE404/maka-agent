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

import { Text, View, type JSX } from 'nsh';
import { Button, Menu, MenuItem } from 'nsh/base';
import { Icon } from './Icon';
import { tr } from './locale';
import { SettingsLede } from './SettingsPage';
import {
  C,
  captionTextStyle,
  controlDisabledStyle,
  floatingStyle,
  menuRowHoverStyle,
  menuRowStyle,
  quietFocusStyle,
} from './ui';

export function ChannelFlowHeader(props: {
  path: string;
  title: string;
  hint: string;
  back?: () => void;
  backDisabled?: boolean;
  menu?: JSX.Element;
}) {
  return (
    <View>
      <View style={{ flexDirection: 'row', alignItems: 'center', paddingHorizontal: 12 }}>
        <If
          when={props.back}
          else={<Text style={{ ...captionTextStyle, color: C.muted, flex: 1 }}>{props.path}</Text>}
        >
          <Button
            accessibilityLabel={tr('Back')}
            disabled={props.backDisabled}
            onPress={props.back}
            style={{ flex: 1, alignItems: 'flex-start' }}
            focusStyle={quietFocusStyle()}
            disabledStyle={controlDisabledStyle}
          >
            <Text style={{ ...captionTextStyle, color: C.muted }}>{props.path}</Text>
          </Button>
        </If>
        <If when={props.menu}>
          <Menu
            align="end"
            offset={8}
            margin={8}
            popupStyle={{ ...floatingStyle(), minWidth: 220 }}
            trigger={
              <Button
                accessibilityLabel={tr('More options')}
                style={{ width: 24, height: 16, alignItems: 'center', justifyContent: 'center' }}
                focusStyle={quietFocusStyle()}
              >
                <Icon name="more" size={16} color={C.muted} />
              </Button>
            }
          >
            {props.menu}
          </Menu>
        </If>
      </View>
      <Text
        role="header"
        style={{
          fontSize: 18,
          lineHeight: 24,
          fontWeight: '600',
          color: C.text,
          marginTop: 20,
          marginBottom: 8,
          paddingHorizontal: 12,
        }}
      >
        {props.title}
      </Text>
      <SettingsLede>{props.hint}</SettingsLede>
    </View>
  );
}

export function ChannelMenuAction(props: {
  label: string;
  disabled?: boolean;
  selected?: boolean;
  danger?: boolean;
  run(): void;
}) {
  return (
    <MenuItem
      accessibilityLabel={props.label}
      disabled={props.disabled}
      onSelect={props.run}
      style={menuRowStyle()}
      hoverStyle={menuRowHoverStyle()}
    >
      <Text style={{ ...captionTextStyle, flex: 1, color: props.danger ? C.danger : C.text }}>
        {props.label}
      </Text>
      <If when={props.selected}>
        <Icon name="check" size={14} color={C.accent} />
      </If>
    </MenuItem>
  );
}

export function ChannelStatusTag(props: { children: string }) {
  return (
    <View
      style={{ backgroundColor: C.raised, borderRadius: 4, paddingHorizontal: 6, flexShrink: 1 }}
    >
      <Text style={{ ...captionTextStyle, color: C.text }}>{props.children}</Text>
    </View>
  );
}
