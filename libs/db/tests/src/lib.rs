#[cfg(test)]
mod tests {
    use metor_proto::types::short_id;

    use arrow::{array::AsArray, datatypes::Float64Type};
    use metor_db::{DB, Error, Server};
    use metor_proto::{
        types::{ComponentId, IntoLenPacket, LenPacket, Msg, PrimType, Timestamp},
        vtable::builder::{component, raw_field, raw_table, schema, timestamp, vtable},
    };
    use metor_proto_stellar::Client;
    use postcard_schema::{Schema, schema::owned::OwnedNamedType};
    use std::{net::SocketAddr, sync::Arc, time::Duration};
    use stellarator::{net::TcpListener, sleep, spawn, struc_con::stellar, test};
    use zerocopy::FromBytes;
    use zerocopy::IntoBytes;

    use metor_proto_wkt::*;

    async fn setup_test_db() -> Result<(SocketAddr, Arc<DB>), Error> {
        let subscriber = tracing_subscriber::FmtSubscriber::new();
        let _ = tracing::subscriber::set_global_default(subscriber);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let temp_dir = std::env::temp_dir().join(format!("metor_db_test_{}", fastrand::u64(..)));
        if temp_dir.exists() {
            std::fs::remove_dir_all(&temp_dir).unwrap();
        }

        let server = Server::from_listener(listener, temp_dir)?;
        let db = server.db.clone();

        stellar(move || async { server.run().await });

        Ok((addr, db))
    }

    /// Waits for `done`, since the db persists what it receives on its own
    /// thread.
    async fn eventually(mut done: impl FnMut() -> bool) {
        for _ in 0..400 {
            if done() {
                return;
            }
            sleep(Duration::from_millis(25)).await;
        }
        panic!("the db never caught up");
    }

    /// How many of `component`'s samples the db has persisted.
    fn persisted(db: &DB, component: ComponentId) -> usize {
        db.with_state(|state| {
            state.get_component(component).map_or(0, |c| {
                c.time_series
                    .list()
                    .iter()
                    .map(|node| node.timestamps().len())
                    .sum()
            })
        })
    }

    #[test]
    async fn test_connect() {
        let (_client, _db) = setup_test_db().await.unwrap();
    }

    /// Sequence/alarm messages have no handler arm by design — recording
    /// them in the msg log IS their pub/sub path. The node-protocol guard
    /// must not swallow them (it did once; the sequence view went blank).
    #[test]
    async fn reserved_wkt_messages_still_record_as_telemetry() {
        let (addr, db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();
        let event = SequenceChannelEvent {
            channel: "adcs".to_string(),
            kind: SequenceEventKind::Started,
        };
        client.send(&event).await.0.unwrap();
        let mut recorded = false;
        for _ in 0..40 {
            sleep(Duration::from_millis(50)).await;
            recorded = db.with_state_mut(|state| {
                state
                    .get_or_insert_msg_log(SequenceChannelEvent::ID, &db.path)
                    .is_ok_and(|log| log.latest().is_some())
            });
            if recorded {
                break;
            }
        }
        assert!(recorded, "sequence event was not recorded in the msg log");
    }

    #[test]
    async fn peer_store_conforms() {
        let (addr, _db) = setup_test_db().await.unwrap();
        let store = metor_db::store::PeerStore::new(addr);
        let scratch = std::env::temp_dir().join(format!("metor_peer_conf_{}", fastrand::u64(..)));
        std::fs::create_dir_all(&scratch).unwrap();
        metor_db::store::conformance::run(&store, &scratch).await;
        std::fs::remove_dir_all(&scratch).ok();
    }

    /// History sealed on the remote before a mirror ever connects must
    /// show up locally as fetchable remote-only coverage and hydrate on
    /// request.
    #[test]
    async fn remote_db_seeds_preconnect_history() {
        use metor_db::store::{NodeKey, NodeStore, SealedNode};

        let (addr, _src_db) = setup_test_db().await.unwrap();

        // Pre-connect history: one sealed node pushed into the server the
        // same way an offloading peer would.
        let scratch = std::env::temp_dir().join(format!("metor_seed_{}", fastrand::u64(..)));
        std::fs::create_dir_all(&scratch).unwrap();
        let component_id = ComponentId(4242);
        let node_dir = scratch.join("1000");
        let (node, mut writer) =
            metor_db::time_series::TimeSeriesNode::create(&node_dir, Timestamp(1_000), 8).unwrap();
        for i in 0..64i64 {
            writer
                .push(Timestamp(1_000 + i), &(1_000 + i).to_le_bytes())
                .unwrap();
        }
        let seal = metor_db::seal::seal_node(&node, &node_dir)
            .unwrap()
            .unwrap();
        let node_schema = metor_proto::schema::Schema::new(PrimType::U64, [1usize]).unwrap();
        let store = metor_db::store::PeerStore::new(addr);
        store
            .put(
                NodeKey {
                    component_id,
                    component_name: "seed.test",
                    schema: &node_schema,
                    start_ts: seal.start_ts,
                    checksum: seal.checksum,
                },
                SealedNode::from_node(&node, seal).unwrap(),
            )
            .await
            .unwrap();

        let local_dir =
            std::env::temp_dir().join(format!("metor_db_seed_local_{}", fastrand::u64(..)));
        let local_db = Arc::new(DB::create(local_dir).unwrap());
        let remote = metor_db::remote::RemoteDb::new(addr);
        let hydrator = remote.hydrator();
        remote.spawn(local_db.clone());

        let mut seeded = false;
        for _ in 0..40 {
            sleep(Duration::from_millis(50)).await;
            seeded = local_db.with_state(|state| {
                state.get_component(component_id).is_some_and(|c| {
                    c.time_series
                        .manifest()
                        .span(Timestamp(1_000))
                        .is_some_and(|span| span.seal.checksum == seal.checksum)
                })
            });
            if seeded {
                break;
            }
        }
        assert!(seeded, "local db never seeded the remote manifest");

        hydrator.request(
            component_id,
            Timestamp(1_000)..Timestamp(1_064),
            metor_db::remote::HydratePriority::Visible,
        );
        let mut hydrated = false;
        for _ in 0..40 {
            sleep(Duration::from_millis(50)).await;
            hydrated = local_db.with_state(|state| {
                state.get_component(component_id).is_some_and(|c| {
                    c.time_series
                        .latest()
                        .is_some_and(|latest| latest.data() == 1_063i64.to_le_bytes().as_slice())
                })
            });
            if hydrated {
                break;
            }
        }
        assert!(hydrated, "seeded span never hydrated");
        std::fs::remove_dir_all(&scratch).ok();
    }

    /// The LoD engine must derive hidden min/max companions from sealed
    /// history, publish their metadata (which a mirror then syncs), and
    /// keep them off the live stream — a mirror only ever receives LoD
    /// data through manifest seeding + hydration of sealed spans.
    #[test]
    async fn lod_companions_derive_from_sealed_history() {
        use metor_db::store::{NodeKey, NodeStore, SealedNode};

        let (addr, db) = setup_test_db().await.unwrap();
        let scratch = std::env::temp_dir().join(format!("metor_lod_{}", fastrand::u64(..)));
        std::fs::create_dir_all(&scratch).unwrap();
        let component_id = ComponentId(777);
        let node_schema = metor_proto::schema::Schema::new(PrimType::U64, [1usize]).unwrap();
        let store = metor_db::store::PeerStore::new(addr);

        for start in [0i64, 1_000] {
            let node_dir = scratch.join(start.to_string());
            let (node, mut writer) =
                metor_db::time_series::TimeSeriesNode::create(&node_dir, Timestamp(start), 8)
                    .unwrap();
            for i in 0..64i64 {
                writer
                    .push(Timestamp(start + i), &((start + i) as u64).to_le_bytes())
                    .unwrap();
            }
            let seal = metor_db::seal::seal_node(&node, &node_dir)
                .unwrap()
                .unwrap();
            store
                .put(
                    NodeKey {
                        component_id,
                        component_name: "lod.test",
                        schema: &node_schema,
                        start_ts: seal.start_ts,
                        checksum: seal.checksum,
                    },
                    SealedNode::from_node(&node, seal).unwrap(),
                )
                .await
                .unwrap();
        }

        metor_db::lod::spawn(db.clone());

        // The engine derives companions from the sealed history and emits
        // the complete buckets behind the sealed frontier.
        let mut lod_ids: Vec<ComponentId> = Vec::new();
        for _ in 0..40 {
            sleep(Duration::from_millis(50)).await;
            lod_ids = db.with_state(|state| {
                state
                    .component_metadata_iter()
                    .filter(|(_, meta)| {
                        meta.metadata
                            .get(metor_db::lod::LOD_SOURCE_ID_KEY)
                            .is_some_and(|v| v == &component_id.0.to_string())
                    })
                    .map(|(id, _)| *id)
                    .collect()
            });
            let finest_has_data = lod_ids.iter().any(|id| {
                db.with_state(|state| {
                    state
                        .get_component(*id)
                        .is_some_and(|c| c.time_series.latest().is_some())
                })
            });
            if finest_has_data {
                break;
            }
        }
        assert!(!lod_ids.is_empty(), "lod engine never created companions");

        let (finest, bucket_us) = db.with_state(|state| {
            let mut levels: Vec<(u64, ComponentId, i64)> = lod_ids
                .iter()
                .filter_map(|id| {
                    let meta = state.get_component_metadata(*id)?;
                    assert!(meta.is_hidden(), "lod companions must be hidden");
                    let ratio = meta
                        .metadata
                        .get(metor_db::lod::LOD_RATIO_KEY)?
                        .parse()
                        .ok()?;
                    let bucket = meta
                        .metadata
                        .get(metor_db::lod::LOD_BUCKET_US_KEY)?
                        .parse()
                        .ok()?;
                    Some((ratio, *id, bucket))
                })
                .collect();
            levels.sort_unstable_by_key(|(ratio, ..)| *ratio);
            let (_, id, bucket) = levels[0];
            (state.get_component(id).cloned().unwrap(), bucket)
        });
        // Schema is [2, ..source shape] f32: min then max per element.
        assert_eq!(finest.schema.prim_type, PrimType::F32);
        assert_eq!(finest.schema.dim.as_slice(), &[2, 1]);

        // The first bucket folds the first sealed node's extremes exactly.
        let latest = finest.time_series.latest().expect("buckets emitted");
        let slice = finest
            .time_series
            .get_range(Timestamp(i64::MIN)..Timestamp(i64::MAX))
            .unwrap();
        let node_slices: Vec<_> = slice.as_iter().collect();
        let first = node_slices.last().unwrap();
        let first_min = f32::from_le_bytes(first.data()[0..4].try_into().unwrap());
        let first_max = f32::from_le_bytes(first.data()[4..8].try_into().unwrap());
        assert_eq!(first_min, 0.0);
        assert_eq!(first_max, 63.0);
        // Buckets stop at the sealed frontier and stamp midpoints.
        assert!(latest.timestamp().0 < 1_064 + bucket_us);

        // A mirror syncs the hidden metadata, and may list the companion's
        // unsealed head as remote-only history to fetch, but never takes its
        // samples from the live stream, which carries no hidden components.
        let local_dir =
            std::env::temp_dir().join(format!("metor_db_lod_local_{}", fastrand::u64(..)));
        let local_db = Arc::new(DB::create(local_dir).unwrap());
        metor_db::remote::RemoteDb::new(addr).spawn(local_db.clone());
        let lod_id = finest.component_id;
        let mut metadata_synced = false;
        for _ in 0..40 {
            sleep(Duration::from_millis(50)).await;
            metadata_synced = local_db.with_state(|state| {
                state
                    .get_component_metadata(lod_id)
                    .is_some_and(|meta| meta.is_hidden())
            });
            if metadata_synced {
                break;
            }
        }
        assert!(metadata_synced, "mirror never synced lod metadata");
        assert!(
            local_db.with_state(|state| {
                state
                    .get_component(lod_id)
                    .is_none_or(|c| c.time_series.latest().is_none())
            }),
            "lod component leaked onto the mirror through the live stream"
        );
        std::fs::remove_dir_all(&scratch).ok();
    }

    #[test]
    async fn remote_db_mirrors_live_data() {
        let (addr, _src_db) = setup_test_db().await.unwrap();
        let mut producer = Client::connect(addr).await.unwrap();
        let vtable = vtable([raw_field(
            0,
            16,
            schema(PrimType::F64, &[2], component("mirror_test")),
        )]);
        producer
            .send(&VTableMsg {
                id: 2u64.to_le_bytes(),
                vtable,
            })
            .await
            .0
            .unwrap();

        let local_dir = std::env::temp_dir().join(format!("metor_db_mirror_{}", fastrand::u64(..)));
        let local_db = Arc::new(DB::create(local_dir).unwrap());
        metor_db::remote::RemoteDb::new(addr).spawn(local_db.clone());
        // Let the mirror connect and subscribe before data flows.
        sleep(Duration::from_millis(300)).await;

        let floats = [4.0f64, 5.0];
        let mut pkt = LenPacket::table(2u64.to_le_bytes(), 16);
        pkt.extend_aligned(&floats);
        producer.send(pkt).await.0.unwrap();

        let mut mirrored = false;
        for _ in 0..40 {
            sleep(Duration::from_millis(50)).await;
            mirrored = local_db.with_state(|state| {
                state
                    .get_component(ComponentId::new("mirror_test"))
                    .and_then(|c| c.time_series.latest())
                    .is_some_and(|latest| latest.data() == floats.as_bytes())
            });
            if mirrored {
                break;
            }
        }
        assert!(mirrored, "local db never mirrored the live sample");
    }

    /// Every record of a log, oldest first, after a flush (the WAL trails
    /// the persisted head by one persist pass).
    fn log_records(db: &Arc<DB>, id: metor_proto::types::PacketId) -> Vec<(Timestamp, Vec<u8>)> {
        let Ok(log) = db.with_state_mut(|s| s.get_or_insert_msg_log(id, &db.path).cloned()) else {
            return Vec::new();
        };
        log.flush().unwrap();
        let Some(slice) = log.get_range(Timestamp(i64::MIN)..Timestamp(i64::MAX)) else {
            return Vec::new();
        };
        let mut out: Vec<(Timestamp, Vec<u8>)> = slice
            .as_iter()
            .flat_map(|node| {
                node.msgs()
                    .map(|(ts, msg)| (ts, msg.to_vec()))
                    .collect::<Vec<_>>()
            })
            .collect();
        out.sort_by_key(|(ts, _)| *ts);
        out
    }

    fn mirror_db(addr: SocketAddr) -> Arc<DB> {
        let dir = std::env::temp_dir().join(format!("metor_db_mirror_{}", fastrand::u64(..)));
        let db = Arc::new(DB::create(dir).unwrap());
        metor_db::remote::RemoteDb::new(addr).spawn(db.clone());
        db
    }

    /// A mirror that has its peer read from storage misses nothing either.
    #[test]
    async fn remote_db_mirrors_message_logs_from_storage() {
        let (addr, src_db) = setup_test_db().await.unwrap();
        src_db.push_msg(Timestamp(1), MIRROR_LOG, b"seed").unwrap();
        let dir = std::env::temp_dir().join(format!("metor_db_mirror_{}", fastrand::u64(..)));
        let local_db = Arc::new(DB::create(dir).unwrap());
        metor_db::remote::RemoteDb::new(addr)
            .msg_source(MsgSource::Storage)
            .spawn(local_db.clone());
        let probe = local_db.clone();
        wait_for(
            move || log_records(&probe, MIRROR_LOG).len() == 1,
            "the seed",
        )
        .await;
        for number in 0..50u8 {
            src_db
                .push_msg(Timestamp(2 + number as i64), MIRROR_LOG, &[number])
                .unwrap();
        }
        let probe = local_db.clone();
        wait_for(
            move || log_records(&probe, MIRROR_LOG).len() == 51,
            "the live records",
        )
        .await;
        let live: Vec<_> = log_records(&local_db, MIRROR_LOG)[1..]
            .iter()
            .map(|(_, record)| record[0])
            .collect();
        assert_eq!(live, (0..50).collect::<Vec<u8>>());
    }

    async fn wait_for(pred: impl Fn() -> bool, what: &str) {
        for _ in 0..80 {
            if pred() {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
        panic!("never saw {what}");
    }

    const MIRROR_LOG: metor_proto::types::PacketId = short_id([0x41, 7]);
    const MIRROR_CMD: metor_proto::types::PacketId = short_id([0x42, 7]);

    /// `SyncMsgs` carries a log's metadata, its latest record with the
    /// source timestamp, and every record pushed afterwards.
    #[test]
    async fn remote_db_mirrors_message_logs() {
        let (addr, src_db) = setup_test_db().await.unwrap();
        src_db
            .with_state_mut(|s| {
                s.set_msg_metadata(
                    MIRROR_LOG,
                    MsgMetadata {
                        name: "mirror_log".to_string(),
                        schema: OwnedNamedType {
                            name: "MirrorLog".to_string(),
                            ty: postcard_schema::schema::owned::OwnedDataModelType::U8,
                        },
                        metadata: Default::default(),
                    },
                    &src_db.path,
                )
            })
            .unwrap();
        src_db
            .push_msg(Timestamp(100), MIRROR_LOG, b"seed")
            .unwrap();

        let local_db = mirror_db(addr);
        let probe = local_db.clone();
        wait_for(
            move || log_records(&probe, MIRROR_LOG) == vec![(Timestamp(100), b"seed".to_vec())],
            "the seeded record with its source timestamp",
        )
        .await;
        assert_eq!(
            local_db.with_state(|s| s
                .msg_log_iter()
                .find(|(id, _)| *id == MIRROR_LOG)
                .and_then(|(_, meta)| meta.map(|m| m.name.clone()))),
            Some("mirror_log".to_string()),
            "the log's metadata crossed with it",
        );

        src_db
            .push_msg(Timestamp(101), MIRROR_LOG, b"live")
            .unwrap();
        let probe = local_db.clone();
        wait_for(
            move || log_records(&probe, MIRROR_LOG).len() == 2,
            "the live record",
        )
        .await;
        assert_eq!(
            log_records(&local_db, MIRROR_LOG),
            vec![
                (Timestamp(100), b"seed".to_vec()),
                (Timestamp(101), b"live".to_vec()),
            ]
        );
    }

    /// A command the peer advertises rides the mirror connection up from
    /// the live edge, and never comes back down.
    #[test]
    async fn remote_db_forwards_advertised_commands_and_never_echoes() {
        let (addr, src_db) = setup_test_db().await.unwrap();
        src_db.set_identity(None, vec![MIRROR_CMD]);
        // Queued on the server before connect: the command log never streams.
        src_db.push_msg(Timestamp(1), MIRROR_CMD, b"stale").unwrap();

        let local_db = mirror_db(addr);
        sleep(Duration::from_millis(300)).await;
        local_db.push_msg(Timestamp(2), MIRROR_CMD, b"go").unwrap();

        let probe = src_db.clone();
        wait_for(
            move || {
                log_records(&probe, MIRROR_CMD)
                    .iter()
                    .any(|(_, msg)| msg == b"go")
            },
            "the forwarded command",
        )
        .await;

        sleep(Duration::from_millis(300)).await;
        assert_eq!(
            log_records(&local_db, MIRROR_CMD),
            vec![(Timestamp(2), b"go".to_vec())],
            "the command neither echoed back nor replayed the server's",
        );
    }

    /// A mirror re-advertises its peer's described commands, so a client of
    /// the mirror can build one, and a command it sends rides the mirror's
    /// own forwarder on up to the peer.
    #[test]
    async fn mirror_relays_described_commands_to_its_peer() {
        let (src_addr, src_db) = setup_test_db().await.unwrap();
        let command = CommandInfo {
            id: MIRROR_CMD,
            kind: CommandKind::Msg(MsgMetadata {
                name: "fire".to_string(),
                schema: OwnedNamedType {
                    name: "Fire".to_string(),
                    ty: postcard_schema::schema::owned::OwnedDataModelType::U8,
                },
                metadata: Default::default(),
            }),
        };
        src_db.set_identity(None, vec![MIRROR_CMD]);
        src_db.add_commands(std::slice::from_ref(&command));

        // The relay must know the command before the client's handshake,
        // which is when the client learns what to forward.
        let (relay_addr, relay_db) = setup_test_db().await.unwrap();
        metor_db::remote::RemoteDb::new(src_addr).spawn(relay_db.clone());
        let probe = relay_db.clone();
        wait_for(
            move || !probe.commands().is_empty(),
            "the relay learning the command",
        )
        .await;

        let client_db = mirror_db(relay_addr);
        let probe = client_db.clone();
        let expected = vec![command.clone()];
        wait_for(
            move || probe.commands() == expected,
            "the client learning the command through the relay",
        )
        .await;
        sleep(Duration::from_millis(300)).await;
        client_db.push_msg(Timestamp(2), MIRROR_CMD, b"go").unwrap();

        let probe = src_db.clone();
        wait_for(
            move || {
                log_records(&probe, MIRROR_CMD)
                    .iter()
                    .any(|(_, msg)| msg == b"go")
            },
            "the command relayed to the source",
        )
        .await;
    }

    #[test]
    async fn test_send_data() {
        let (addr, db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();
        let vtable = vtable([raw_field(
            0,
            16,
            schema(PrimType::F64, &[2], component("test")),
        )]);
        client
            .send(&VTableMsg {
                id: 1u64.to_le_bytes(),
                vtable,
            })
            .await
            .0
            .unwrap();
        let mut pkt = LenPacket::table(1u64.to_le_bytes(), 16);
        let floats = [1.0f64, 2.0];
        pkt.extend_aligned(&floats);
        client.send(pkt).await.0.unwrap();
        eventually(|| persisted(&db, "test".into()) == 1).await;
        db.with_state(|state| {
            let c = state
                .get_component(ComponentId::new("test"))
                .expect("missing component");
            let latest = c.time_series.latest().expect("missing latest value");
            assert_eq!(latest.data(), floats.as_bytes());
        })
    }

    #[test]
    async fn test_vtable_stream() {
        let (addr, _db) = setup_test_db().await.unwrap();
        let mut tx_client = Client::connect(addr).await.unwrap();
        let mut rx_client = Client::connect(addr).await.unwrap();

        let component_id = ComponentId::new("temperature");

        let vtable = vtable([raw_field(
            0,
            8,
            schema(PrimType::F64, &[1], component(component_id)),
        )]);

        let vtable_id = 1u64.to_le_bytes();
        let msg = VTableMsg {
            id: vtable_id,
            vtable: vtable.clone(),
        };
        let vtable_stream = VTableStream { id: vtable_id };
        tx_client.send(&msg).await.0.unwrap();
        // The reply means the server has handled the vtable.
        tx_client
            .request(&GetSchema { component_id })
            .await
            .unwrap();
        let mut sub = rx_client.stream(&vtable_stream).await.unwrap();

        let StreamReply::VTable(_) = sub.next().await.unwrap() else {
            panic!("unexpected reply type");
        };
        spawn(async move {
            for i in 0..5 {
                sleep(Duration::from_millis(50)).await;
                let value = i as f64;
                let mut pkt = LenPacket::table(vtable_id, 8);
                pkt.extend_aligned(&[value]);
                tx_client.send(pkt).await.0.unwrap();
            }
        });
        for i in 0..5 {
            let StreamReply::Table(table) = sub.next().await.unwrap() else {
                panic!("unexpected reply type");
            };
            let expected_value = i as f64;
            assert_eq!(&table.buf[..], expected_value.as_bytes());
        }
    }

    #[test]
    async fn test_dump_metadata() {
        let (addr, _db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();
        let component_id = ComponentId::new("test_component");
        let component_metadata = SetComponentMetadata::new(component_id, "Test Component")
            .metadata(
                [("baz".to_string(), "bang".to_string())]
                    .into_iter()
                    .collect(),
            );

        client.send(&component_metadata).await.0.unwrap();
        sleep(Duration::from_millis(100)).await;
        let mut response = client.request(&DumpMetadata).await.unwrap();
        response.component_metadata.sort_by_key(|c| c.component_id);
        assert_eq!(
            response.component_metadata,
            &[ComponentMetadata {
                component_id,
                name: "Test Component".to_string(),
                metadata: [("baz".to_string(), "bang".to_string())]
                    .into_iter()
                    .collect(),
            },]
        )
    }

    #[test]
    async fn test_sql_query() {
        let (addr, db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();

        let component_id = ComponentId::new("cpu_temperature");

        let vtable = vtable([raw_field(
            0,
            8,
            schema(PrimType::F64, &[1], component(component_id)),
        )]);

        client
            .send(&SetComponentMetadata::new(component_id, "cpu_temperature"))
            .await
            .0
            .unwrap();

        let vtable_id = 1u64.to_le_bytes();
        client
            .send(&VTableMsg {
                id: vtable_id,
                vtable,
            })
            .await
            .0
            .unwrap();

        for i in 0..5 {
            let value = i as f64 * 10.0;
            let mut pkt = LenPacket::table(vtable_id, 8);
            pkt.extend_aligned(&[value]);
            client.send(pkt).await.0.unwrap();
        }

        eventually(|| persisted(&db, component_id) == 5).await;

        println!("sending query");
        let sql = "SELECT * FROM cpu_temperature";
        let mut stream = client.stream(&SQLQuery(sql.to_string())).await.unwrap();
        let mut batches = vec![];
        loop {
            let msg = stream.next().await.unwrap();
            let Some(batch) = msg.batch else {
                break;
            };
            let mut decoder = arrow::ipc::reader::StreamDecoder::new();
            let mut buffer = arrow::buffer::Buffer::from(batch.into_owned());
            if let Some(batch) = decoder.decode(&mut buffer).unwrap() {
                batches.push(batch);
            }
        }
        let batch = &batches[0];
        let arr = batch
            .column_by_name("value")
            .unwrap()
            .as_fixed_size_list();
        let arr = arr.values();
        let arr = arr.as_primitive::<Float64Type>();
        assert_eq!(arr.values(), &[0.0, 10.0, 20.0, 30.0, 40.0]);
    }

    #[test]
    async fn test_get_time_series() {
        let (addr, db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();

        let component_id = ComponentId::new("sensor_data");

        let vtable = vtable([raw_field(
            0,
            8,
            timestamp(
                raw_table(8, 8),
                schema(PrimType::F64, &[], component(component_id)),
            ),
        )]);

        let vtable_id = 1u64.to_le_bytes();
        client
            .send(&VTableMsg {
                id: vtable_id,
                vtable,
            })
            .await
            .0
            .unwrap();

        let timestamps = [
            Timestamp(1000),
            Timestamp(2000),
            Timestamp(3000),
            Timestamp(4000),
            Timestamp(5000),
        ];

        for t in &timestamps {
            let mut pkt = LenPacket::table(vtable_id, 8);
            pkt.extend_aligned(&[t.0 as f64]);
            pkt.extend_aligned(&[t.0]);
            sleep(Duration::from_millis(10)).await;
            client.send(pkt).await.0.unwrap();
        }

        eventually(|| persisted(&db, component_id) == 5).await;

        // Query the time series data
        let query = GetTimeSeries {
            id: vtable_id,
            limit: Some(256),
            ..GetTimeSeries::range(component_id, Timestamp(0)..Timestamp(10000))
        };

        let time_series = client.request(&query).await.unwrap();

        let data = <[f64]>::ref_from_bytes(time_series.data().unwrap()).unwrap();
        assert_eq!(data, &[1000.0, 2000.0, 3000.0, 4000.0, 5000.0]);
        assert_eq!(time_series.timestamps().unwrap(), &timestamps);
    }

    #[test]
    async fn test_get_schema() {
        let (addr, _db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();

        let component_id = ComponentId::new("test_component");
        let vtable = vtable([raw_field(
            0,
            8,
            schema(PrimType::F64, &[1], component(component_id)),
        )]);

        client
            .send(&VTableMsg {
                id: 1u64.to_le_bytes(),
                vtable,
            })
            .await
            .0
            .unwrap();

        sleep(Duration::from_millis(50)).await;

        let get_schema = GetSchema { component_id };
        let SchemaMsg(schema) = client.request(&get_schema).await.unwrap();

        assert_eq!(schema.prim_type(), PrimType::F64);
        assert_eq!(schema.shape(), &[1]);
    }

    #[test]
    async fn test_get_component_metadata() {
        let (addr, _db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();

        let component_id = ComponentId::new("sensor");
        let metadata = SetComponentMetadata::new(component_id, "Temperature Sensor").metadata(
            [("unit".to_string(), "celsius".to_string())]
                .into_iter()
                .collect(),
        );
        client.send(&metadata).await.0.unwrap();

        sleep(Duration::from_millis(50)).await;

        let get_metadata = GetComponentMetadata { component_id };
        let component_metadata = client.request(&get_metadata).await.unwrap();

        assert_eq!(component_metadata.component_id, component_id);
        assert_eq!(component_metadata.name, "Temperature Sensor");
        assert_eq!(component_metadata.metadata.get("unit").unwrap(), "celsius");
    }

    #[test]
    async fn test_dump_schema() {
        let (addr, _db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();

        let component_id1 = ComponentId::new("component1");
        let component_id2 = ComponentId::new("component2");

        let vtable1 = vtable([raw_field(
            0,
            8,
            schema(PrimType::F64, &[1], component(component_id1)),
        )]);

        let vtable2 = vtable([raw_field(
            0,
            4,
            schema(PrimType::F32, &[2, 2], component(component_id2)),
        )]);

        client
            .send(&VTableMsg {
                id: 1u64.to_le_bytes(),
                vtable: vtable1,
            })
            .await
            .0
            .unwrap();

        client
            .send(&VTableMsg {
                id: 2u64.to_le_bytes(),
                vtable: vtable2,
            })
            .await
            .0
            .unwrap();

        sleep(Duration::from_millis(50)).await;

        let resp = client.request(&DumpSchema).await.unwrap();

        assert!(resp.schemas.contains_key(&component_id1));
        assert!(resp.schemas.contains_key(&component_id2));

        let schema1 = &resp.schemas[&component_id1];
        let schema2 = &resp.schemas[&component_id2];

        assert_eq!(schema1.prim_type(), PrimType::F64);
        assert_eq!(schema1.shape(), &[1]);

        assert_eq!(schema2.prim_type(), PrimType::F32);
        assert_eq!(schema2.shape(), &[2, 2]);
    }

    #[test]
    async fn test_msg_metadata_and_get_msgs() {
        let (addr, db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();

        #[derive(postcard_schema::Schema, serde::Deserialize, serde::Serialize)]
        struct Msg {
            i: u32,
        }

        let msg_metadata = SetMsgMetadata {
            id: Msg::ID,
            metadata: MsgMetadata {
                name: "TestMessage".to_string(),
                schema: Msg::SCHEMA.into(),
                metadata: [("category".to_string(), "test".to_string())]
                    .into_iter()
                    .collect(),
            },
        };

        client.send(&msg_metadata).await.0.unwrap();
        sleep(Duration::from_millis(50)).await;

        for i in 0..5 {
            let msg = Msg { i };
            client.send(&msg).await.0.unwrap();
            sleep(Duration::from_millis(10)).await;
        }

        let get_metadata = GetMsgMetadata { msg_id: Msg::ID };
        let metadata = client.request(&get_metadata).await.unwrap();

        assert_eq!(metadata.name, "TestMessage");
        let expected_schema: OwnedNamedType = Msg::SCHEMA.into();
        assert_eq!(metadata.schema, expected_schema);
        assert_eq!(metadata.metadata.get("category").unwrap(), "test");

        let last = postcard::to_allocvec(&Msg { i: 4 }).unwrap();
        eventually(|| {
            db.with_state_mut(|state| {
                state
                    .get_or_insert_msg_log(Msg::ID, &db.path)
                    .unwrap()
                    .latest()
                    .is_some_and(|latest| latest.data().is_some_and(|data| data == last))
            })
        })
        .await;

        let get_msgs = GetMsgs {
            msg_id: Msg::ID,
            range: Timestamp(0)..Timestamp(i64::MAX),
            limit: None,
        };

        let response = client.request(&get_msgs).await.unwrap();

        assert_eq!(response.data.len(), 5);

        for (i, (_, data)) in response.data.iter().enumerate() {
            let msg: Msg = postcard::from_bytes(data).unwrap();
            assert_eq!(msg.i, i as u32);
        }
    }

    #[test]
    async fn test_save_archive() {
        let (addr, db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();

        // Create some test data
        let component_id = ComponentId::new("archive_test");

        // Set metadata for our test data
        client
            .send(&SetComponentMetadata::new(component_id, "TestComponent"))
            .await
            .0
            .unwrap();

        let vtable = vtable([raw_field(
            0,
            8,
            schema(PrimType::F64, &[1], component(component_id)),
        )]);

        let vtable_id = 1u64.to_le_bytes();
        client
            .send(&VTableMsg {
                id: vtable_id,
                vtable,
            })
            .await
            .0
            .unwrap();

        // Send some data - we'll use specific values for easy verification
        let test_values = [10.5f64, 20.5, 30.5];
        for &value in &test_values {
            let mut pkt = LenPacket::table(vtable_id, 8);
            pkt.extend_aligned(&[value]);
            client.send(pkt).await.0.unwrap();
            sleep(Duration::from_millis(10)).await;
        }

        eventually(|| persisted(&db, component_id) == 3).await;

        let temp_dir = std::env::temp_dir();
        let archive_path = temp_dir.join(format!("test_archive_{}", fastrand::u64(..)));

        let save_archive = SaveArchive {
            path: archive_path.clone(),
            format: ArchiveFormat::ArrowIpc,
        };

        let response = client.request(&save_archive).await.unwrap();
        assert_eq!(response.path, archive_path);
        assert!(archive_path.exists());

        let file = std::fs::File::open(archive_path.join("TestComponent.arrow")).unwrap();
        let mut reader = arrow::ipc::reader::FileReader::try_new(file, None).unwrap();
        let batch = reader.next().unwrap().unwrap();
        assert_eq!(batch.num_columns(), 2);
        assert_eq!(batch.num_rows(), 3);
        let _ = batch.column_by_name("time").unwrap();
        let component = batch.column_by_name("TestComponent").unwrap();
        let values = component
            .as_fixed_size_list()
            .values()
            .as_primitive::<Float64Type>()
            .values();
        assert_eq!(values, &[10.5, 20.5, 30.5]);
    }

    #[test]
    async fn test_error_handling_invalid_query() {
        let (addr, _db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();

        let invalid_sql = "SELECT * FROM nonexistent_table";
        let mut sub = client
            .stream(&SQLQuery(invalid_sql.to_string()))
            .await
            .unwrap();
        sub.next().await.expect_err("sql query didnt return err");
    }

    #[test]
    async fn test_gt_time_series_not_found() {
        let (addr, _db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();

        let component_id = ComponentId::new("test_component");

        client
            .send(&VTableMsg {
                id: 1u64.to_le_bytes(),
                vtable: vtable([raw_field(
                    0,
                    4,
                    schema(PrimType::F32, &[], component(component_id)),
                )]),
            })
            .await
            .0
            .unwrap();

        let query = GetTimeSeries {
            id: 1u64.to_le_bytes(),
            limit: None,
            ..GetTimeSeries::range(component_id, Timestamp(0)..Timestamp(10000))
        };

        // A component with no samples answers with nothing, vouching for
        // the whole range rather than failing.
        let reply = client.request(&query).await.unwrap();
        assert_eq!(reply.len, 0);
        assert_eq!(reply.covered, Timestamp(0)..Timestamp(10000));

        // Now try with non-existent component
        let non_existent_component_id = ComponentId::new("non_existent_component");

        let query = GetTimeSeries {
            id: 1u64.to_le_bytes(),
            limit: None,
            ..GetTimeSeries::range(non_existent_component_id, Timestamp(0)..Timestamp(10000))
        };

        // Should return an error for non-existent component
        let result = client.request(&query).await;
        assert!(
            result.is_err(),
            "Request for non-existent component should fail"
        );
    }

    #[test]
    async fn test_get_schema_not_found() {
        let (addr, _db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();

        let non_existent_component_id = ComponentId::new("non_existent_component");

        let get_schema = GetSchema {
            component_id: non_existent_component_id,
        };

        let result = client.request(&get_schema).await;
        let Err(metor_proto_stellar::Error::Response(resp)) = result else {
            panic!("invalid error");
        };
        assert_eq!(
            metor_db::Error::ComponentNotFound(non_existent_component_id).to_string(),
            resp.description
        );
    }

    #[test]
    async fn test_get_component_metadata_not_found() {
        let (addr, _db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();

        // Try to get metadata for a non-existent component
        let non_existent_component_id = ComponentId::new("non_existent_component");

        let get_metadata = GetComponentMetadata {
            component_id: non_existent_component_id,
        };

        let result = client.request(&get_metadata).await.unwrap_err();
        let metor_proto_stellar::Error::Response(resp) = result else {
            panic!("invalid error");
        };
        assert_eq!(
            metor_db::Error::ComponentNotFound(non_existent_component_id).to_string(),
            resp.description
        );
    }

    #[test]
    async fn test_get_msg_metadata_not_found() {
        let (addr, _db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();

        let msg_id = 9999u64.to_le_bytes();

        let get_metadata = GetMsgMetadata { msg_id };

        let result = client.request(&get_metadata).await.unwrap_err();
        let metor_proto_stellar::Error::Response(resp) = result else {
            panic!("invalid error");
        };
        assert_eq!(
            metor_db::Error::MsgNotFound(msg_id).to_string(),
            resp.description
        );
    }

    #[test]
    async fn test_get_msgs_not_found() {
        let (addr, _db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();

        // Try to get messages for a non-existent message ID
        let msg_id = 9999u64.to_le_bytes();

        let get_msgs = GetMsgs {
            msg_id,
            range: Timestamp(0)..Timestamp(i64::MAX),
            limit: None,
        };

        let result = client.request(&get_msgs).await.unwrap_err();
        let metor_proto_stellar::Error::Response(resp) = result else {
            panic!("invalid error");
        };
        assert_eq!(resp.description, format!("msg not found {:?}", msg_id));
    }

    #[test]
    async fn test_concurrent_clients() {
        let (addr, db) = setup_test_db().await.unwrap();

        let component_id = ComponentId::new("concurrent_test");

        // Define a vtable that will be used by all clients
        let vtable = vtable([raw_field(
            0,
            8,
            schema(PrimType::F64, &[1], component(component_id)),
        )]);
        let vtable_id = 1u64.to_le_bytes();

        // Set up the vtable and metadata
        let mut setup_client = Client::connect(addr).await.unwrap();
        setup_client
            .send(&VTableMsg {
                id: vtable_id,
                vtable,
            })
            .await
            .0
            .unwrap();
        setup_client
            .send(&SetComponentMetadata::new(
                component_id,
                "Concurrent Test Component",
            ))
            .await
            .0
            .unwrap();
        // The reply means the server has handled everything sent before it.
        let synced = GetComponentMetadata { component_id };
        setup_client.request(&synced).await.unwrap();

        const NUM_CLIENTS: usize = 5;
        const WRITES_PER_CLIENT: usize = 10;

        let mut join_handles = Vec::with_capacity(NUM_CLIENTS);

        for client_id in 0..NUM_CLIENTS {
            let client_addr = addr;
            let client_vtable_id = vtable_id;

            join_handles.push(spawn(async move {
                let mut client = Client::connect(client_addr).await.unwrap();
                let base_value = (client_id * 100) as f64;

                for i in 0..WRITES_PER_CLIENT {
                    let value = base_value + i as f64;
                    let mut pkt = LenPacket::table(client_vtable_id, 8);
                    pkt.extend_aligned(&[value]);
                    client.send(pkt).await.0.unwrap();
                    sleep(Duration::from_millis(5)).await;
                }
                let synced = GetComponentMetadata { component_id };
                client.request(&synced).await.unwrap();
            }));
        }

        for handle in join_handles {
            handle.await.unwrap();
        }

        eventually(|| persisted(&db, component_id) == NUM_CLIENTS * WRITES_PER_CLIENT).await;

        // Verify that data was written by all clients
        let mut verification_client = Client::connect(addr).await.unwrap();
        let query = GetTimeSeries {
            id: vtable_id,
            limit: Some(NUM_CLIENTS * WRITES_PER_CLIENT),
            ..GetTimeSeries::range(component_id, Timestamp(0)..Timestamp(i64::MAX))
        };

        let time_series = verification_client.request(&query).await.unwrap();
        let data = <[f64]>::ref_from_bytes(time_series.data().unwrap()).unwrap();
        assert_eq!(data.len(), NUM_CLIENTS * WRITES_PER_CLIENT);
    }

    #[test]
    async fn test_database_restart() {
        let temp_dir =
            std::env::temp_dir().join(format!("metor_db_restart_test_{}", fastrand::u64(..)));
        let vtable_id = 1u64.to_le_bytes();
        let test_value = 42.0;
        let component_id = ComponentId::new("restart_test");

        {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();

            let server = Server::from_listener(listener, temp_dir.clone()).unwrap();
            let db = server.db.clone();

            stellar(move || async { server.run().await });

            let mut client = Client::connect(addr).await.unwrap();

            client
                .send(&SetComponentMetadata::new(
                    component_id,
                    "Restart Test Component",
                ))
                .await
                .0
                .unwrap();

            let vtable = vtable([raw_field(
                0,
                8,
                schema(PrimType::F64, &[1], component(component_id)),
            )]);
            client
                .send(&VTableMsg {
                    id: vtable_id,
                    vtable,
                })
                .await
                .0
                .unwrap();

            let mut pkt = LenPacket::table(vtable_id, 8);
            pkt.extend_aligned(&[test_value]);
            client.send(pkt).await.0.unwrap();

            eventually(|| persisted(&db, component_id) == 1).await;

            let query = GetTimeSeries {
                id: vtable_id,
                limit: Some(256),
                ..GetTimeSeries::range(component_id, Timestamp(0)..Timestamp(i64::MAX))
            };
            let time_series = client.request(&query).await.unwrap();
            let data_before = <[f64]>::ref_from_bytes(time_series.data().unwrap()).unwrap();
            assert_eq!(data_before, &[test_value]);
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let new_addr = listener.local_addr().unwrap();

        let new_server = Server::from_listener(listener, temp_dir.clone()).unwrap();

        stellar(move || async { new_server.run().await });

        let mut new_client = Client::connect(new_addr).await.unwrap();
        sleep(Duration::from_millis(100)).await;

        let component_metadata = new_client
            .request(&GetComponentMetadata { component_id })
            .await
            .unwrap();
        assert_eq!(component_metadata.name, "Restart Test Component");

        let get_schema = GetSchema { component_id };
        let SchemaMsg(schema) = new_client.request(&get_schema).await.unwrap();
        assert_eq!(schema.prim_type(), PrimType::F64);
        assert_eq!(schema.shape(), &[1]);

        let query = GetTimeSeries {
            id: vtable_id,
            limit: Some(256),
            ..GetTimeSeries::range(component_id, Timestamp(0)..Timestamp(i64::MAX))
        };
        let new_time_series = new_client.request(&query).await.unwrap();
        let data_after = <[f64]>::ref_from_bytes(new_time_series.data().unwrap()).unwrap();
        assert_eq!(data_after, &[test_value]);

        if temp_dir.exists() {
            let _ = std::fs::remove_dir_all(&temp_dir);
        }
    }

    #[test]
    async fn test_large_dataset_performance() {
        let (addr, db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();

        let component_id = ComponentId::new("large_dataset");

        let vtable = vtable([raw_field(
            0,
            800,
            schema(PrimType::F64, &[100], component(component_id)),
        )]);

        let vtable_id = 1u64.to_le_bytes();
        client
            .send(&VTableMsg {
                id: vtable_id,
                vtable,
            })
            .await
            .0
            .unwrap();
        client
            .send(&SetComponentMetadata::new(component_id, "Large Dataset"))
            .await
            .0
            .unwrap();

        for packet_num in 0..20 {
            let mut values = Vec::with_capacity(100);
            for i in 0..100 {
                values.push((packet_num * 100 + i) as f64);
            }

            let mut pkt = LenPacket::table(vtable_id, 800);
            pkt.extend_aligned(&values);
            client.send(pkt).await.0.unwrap();

            if packet_num % 5 == 0 {
                sleep(Duration::from_millis(10)).await;
            }
        }

        eventually(|| persisted(&db, component_id) == 20).await;

        let query_limited = GetTimeSeries {
            id: vtable_id,
            limit: Some(10),
            ..GetTimeSeries::range(component_id, Timestamp(0)..Timestamp(i64::MAX))
        };

        let time_series_limited = client.request(&query_limited).await.unwrap();
        assert!(time_series_limited.timestamps().unwrap().len() <= 10);

        let query_all = GetTimeSeries {
            id: vtable_id,
            limit: None,
            ..GetTimeSeries::range(component_id, Timestamp(0)..Timestamp(i64::MAX))
        };

        let time_series_all = client.request(&query_all).await.unwrap();

        assert!(!time_series_all.timestamps().unwrap().is_empty());

        let data_flat = time_series_all.data().unwrap();
        assert_eq!(data_flat.len() % (100 * 8), 0);
    }

    #[test]
    async fn test_complex_query() {
        let (addr, db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();

        client
            .send(&SetComponentMetadata::new("sensor1.temp", "sensor1.temp"))
            .await
            .0
            .unwrap();

        client
            .send(&SetComponentMetadata::new("sensor2.temp", "sensor2.temp"))
            .await
            .0
            .unwrap();

        // Create vtables for both entities
        let vtable1 = vtable([raw_field(
            0,
            8,
            schema(PrimType::F64, &[], component("sensor1.temp")),
        )]);

        let vtable2 = vtable([raw_field(
            0,
            8,
            schema(PrimType::F64, &[], component("sensor2.temp")),
        )]);

        let vtable_id1 = 1u64.to_le_bytes();
        let vtable_id2 = 2u64.to_le_bytes();

        client
            .send(&VTableMsg {
                id: vtable_id1,
                vtable: vtable1,
            })
            .await
            .0
            .unwrap();

        client
            .send(&VTableMsg {
                id: vtable_id2,
                vtable: vtable2,
            })
            .await
            .0
            .unwrap();

        for i in 0..5 {
            let value = 20.0 + i as f64 * 1.5;
            let mut pkt = LenPacket::table(vtable_id1, 8);
            pkt.extend_aligned(&[value]);
            client.send(pkt).await.0.unwrap();
        }

        for i in 0..5 {
            let value = 15.0 + i as f64 * 0.5;
            let mut pkt = LenPacket::table(vtable_id2, 8);
            pkt.extend_aligned(&[value]);
            client.send(pkt).await.0.unwrap();
            sleep(Duration::from_millis(10)).await;
        }

        eventually(|| {
            ["sensor1.temp", "sensor2.temp"]
                .into_iter()
                .all(|name| persisted(&db, name.into()) == 5)
        })
        .await;

        let sql = "SELECT * FROM sensor1.temp, sensor2.temp WHERE sensor1.temp.value > 22.0";
        let mut stream = client.stream(&SQLQuery(sql.to_string())).await.unwrap();

        let mut batches = vec![];
        loop {
            let msg = stream.next().await.unwrap();
            let Some(batch) = msg.batch else {
                break;
            };
            let mut decoder = arrow::ipc::reader::StreamDecoder::new();
            let mut buffer = arrow::buffer::Buffer::from(batch.into_owned());
            if let Some(batch) = decoder.decode(&mut buffer).unwrap() {
                batches.push(batch);
            }
        }

        let sql_simple = "SELECT * FROM sensor1.temp UNION ALL SELECT * FROM sensor2.temp";
        let mut stream_simple = client
            .stream(&SQLQuery(sql_simple.to_string()))
            .await
            .unwrap();

        let mut all_data = vec![];
        loop {
            let msg = stream_simple.next().await.unwrap();
            let Some(batch) = msg.batch else {
                break;
            };
            let mut decoder = arrow::ipc::reader::StreamDecoder::new();
            let mut buffer = arrow::buffer::Buffer::from(batch.into_owned());
            if let Some(batch) = decoder.decode(&mut buffer).unwrap() {
                all_data.push(batch);
            }
        }

        assert!(!all_data.is_empty());
    }

    #[test]
    async fn test_subscribe_last_updated() {
        let (addr, db) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();
        let mut sub_client = Client::connect(addr).await.unwrap();

        // we subscribe first to ensure we dont miss any last updates
        let mut stream = sub_client.stream(&SubscribeLastUpdated).await.unwrap();

        let component_id = ComponentId::new("test_component");

        let vtable = vtable([raw_field(
            0,
            8,
            schema(PrimType::F64, &[], component(component_id)),
        )]);

        let vtable_id = 1u64.to_le_bytes();
        client
            .send(&VTableMsg {
                id: vtable_id,
                vtable,
            })
            .await
            .0
            .unwrap();

        sleep(Duration::from_millis(50)).await;

        let correct_last_updated = db.last_updated.latest();

        let last_updated = stream.next().await.unwrap();
        assert_eq!(correct_last_updated, last_updated.0);

        let value = 42.0f64;
        let mut pkt = LenPacket::table(vtable_id, 8);
        pkt.extend_aligned(&[value]);
        client.send(pkt).await.0.unwrap();

        sleep(Duration::from_millis(50)).await;

        let correct_last_updated = db.last_updated.latest();

        let last_updated = stream.next().await.unwrap();
        assert_eq!(correct_last_updated, last_updated.0);
    }

    #[test]
    async fn test_invalid_table_schema() {
        let (addr, _) = setup_test_db().await.unwrap();
        let mut client = Client::connect(addr).await.unwrap();

        let component_id = ComponentId::new("test_component");
        {
            let vtable = vtable([raw_field(
                0,
                8,
                schema(PrimType::F64, &[1], component(component_id)),
            )]);

            client
                .send(&VTableMsg {
                    id: 1u64.to_le_bytes(),
                    vtable,
                })
                .await
                .0
                .unwrap();

            let mut pkt = LenPacket::table(1u64.to_le_bytes(), 8);
            pkt.extend_aligned(&[42.0f64]);
            client.send(pkt).await.0.unwrap();
        }

        sleep(Duration::from_millis(10)).await;

        let vtable_different_type = vtable([raw_field(
            0,
            4,
            schema(PrimType::F32, &[1], component(component_id)),
        )]);

        let vtable_id = 2u64.to_le_bytes();
        client
            .send(
                VTableMsg {
                    id: vtable_id,
                    vtable: vtable_different_type,
                }
                .with_request_id(42),
            )
            .await
            .0
            .unwrap();

        let Err(metor_proto_stellar::Error::Response(err)) = client.recv::<()>(42).await else {
            panic!("invalid response");
        };
        assert_eq!(metor_db::Error::SchemaMismatch.to_string(), err.description);
    }

    #[test]
    async fn test_db_reopen() {
        let temp_dir =
            std::env::temp_dir().join(format!("metor_db_persistence_test_{}", fastrand::u64(..)));

        let component_id = ComponentId::new("subscription_test");
        let vtable_id = 1u64.to_le_bytes();
        let test_value = 123.45f64;

        // Define message type for testing
        #[derive(postcard_schema::Schema, serde::Deserialize, serde::Serialize)]
        struct TestMsg {
            value: u32,
            text: String,
        }

        let test_msg = TestMsg {
            value: 42,
            text: "Hello, persistence!".to_string(),
        };

        let set_msg_metadata = SetMsgMetadata {
            id: TestMsg::ID,
            metadata: MsgMetadata {
                name: "TestMessage".to_string(),
                schema: TestMsg::SCHEMA.into(),
                metadata: [("category".to_string(), "persistence_test".to_string())]
                    .into_iter()
                    .collect(),
            },
        };

        {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let server = Server::from_listener(listener, temp_dir.clone()).unwrap();
            let db = server.db.clone();
            stellar(move || async { server.run().await });

            let mut client = Client::connect(addr).await.unwrap();

            client
                .send(
                    &SetComponentMetadata::new(component_id, "Persistence Test Component")
                        .metadata(
                            [("unit".to_string(), "test_unit".to_string())]
                                .into_iter()
                                .collect(),
                        ),
                )
                .await
                .0
                .unwrap();

            let vtable = vtable([raw_field(
                0,
                8,
                schema(PrimType::F64, &[1], component(component_id)),
            )]);

            client
                .send(&VTableMsg {
                    id: vtable_id,
                    vtable,
                })
                .await
                .0
                .unwrap();

            let mut pkt = LenPacket::table(vtable_id, 8);
            pkt.extend_aligned(&[test_value]);
            client.send(pkt).await.0.unwrap();

            client.send(&set_msg_metadata).await.0.unwrap();

            client.send(&test_msg).await.0.unwrap();

            eventually(|| {
                persisted(&db, component_id) == 1
                    && db.with_state_mut(|state| {
                        state
                            .get_or_insert_msg_log(TestMsg::ID, &db.path)
                            .is_ok_and(|log| log.latest().is_some())
                    })
            })
            .await;
        }

        let db = metor_db::DB::open(temp_dir.clone()).unwrap();
        db.with_state_mut(|state| {
            let component = state.get_component_metadata(component_id).unwrap();
            assert_eq!(&component.name, "Persistence Test Component");
            assert_eq!(
                component.metadata.clone(),
                [("unit".to_string(), "test_unit".to_string())]
                    .into_iter()
                    .collect()
            );
            let msg = state.get_or_insert_msg_log(TestMsg::ID, &temp_dir).unwrap();
            let msg_metadata = msg.metadata().unwrap();
            assert_eq!(msg_metadata, &set_msg_metadata.metadata);
            let latest = msg.latest().expect("missing msg");
            let msg_data = latest.data().unwrap();
            assert_eq!(msg_data, postcard::to_allocvec(&test_msg).unwrap());
        });
    }
}
