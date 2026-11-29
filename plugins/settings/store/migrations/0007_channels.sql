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

CREATE TABLE bot_channels (
    id TEXT PRIMARY KEY,
    deployment TEXT NOT NULL,
    installation TEXT NOT NULL CHECK(json_valid(installation)),
    revision INTEGER NOT NULL CHECK(revision > 0),
    generation TEXT NOT NULL,
    provider TEXT NOT NULL,
    enabled INTEGER NOT NULL CHECK(enabled IN (0, 1)),
    config TEXT NOT NULL CHECK(json_valid(config)),
    deleted INTEGER NOT NULL DEFAULT 0 CHECK(deleted IN (0, 1)),
    status TEXT NOT NULL DEFAULT 'stopped'
);
CREATE INDEX bot_channels_installation ON bot_channels(deployment, installation, deleted, enabled);
CREATE TABLE bot_channel_pairings (
    channel TEXT NOT NULL REFERENCES bot_channels(id),
    generation TEXT NOT NULL,
    conversation TEXT NOT NULL,
    sender TEXT NOT NULL,
    approved INTEGER NOT NULL CHECK(approved IN (0, 1)),
    PRIMARY KEY(channel, generation, conversation, sender)
);
CREATE TABLE bot_channel_inbox (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    channel TEXT NOT NULL REFERENCES bot_channels(id),
    generation TEXT NOT NULL,
    conversation TEXT NOT NULL,
    sender TEXT NOT NULL,
    provider_message TEXT NOT NULL,
    text TEXT NOT NULL,
    reply TEXT NOT NULL CHECK(json_valid(reply)),
    operation TEXT NOT NULL UNIQUE,
    session TEXT,
    message TEXT,
    cursor INTEGER NOT NULL DEFAULT 0 CHECK(cursor >= 0),
    finished INTEGER NOT NULL DEFAULT 0 CHECK(finished IN (0, 1)),
    UNIQUE(channel, generation, conversation, sender, provider_message),
    CHECK(message IS NULL OR session IS NOT NULL)
);
CREATE INDEX bot_channel_inbox_pending ON bot_channel_inbox(channel, generation, sequence) WHERE finished=0;
