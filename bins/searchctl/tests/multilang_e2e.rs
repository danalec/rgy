// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end integration tests for multilingual detection, status reporting,
//! and ordered language preference ranking via the `searchctl` binary.

use std::path::PathBuf;
use std::process::Command;

use rgy_core::lang::{LangId, LangProfile};
use rgy_proto::{Json, read_json};

fn temp_workspace(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "rgy-multilang-e2e-{name}-{}-{nanos}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp workspace");
    dir
}

fn json_obj_get<'a>(obj: &'a [(String, Json)], key: &str) -> Option<&'a Json> {
    obj.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn result_paths(stdout: &str) -> Vec<String> {
    let parsed = read_json(stdout.trim()).expect("valid JSON search result");
    let Json::Obj(fields) = parsed else {
        panic!("expected JSON object, got {stdout}");
    };
    let Some(Json::Arr(results)) = json_obj_get(&fields, "results") else {
        panic!("missing results array in {stdout}");
    };
    results
        .iter()
        .map(|item| {
            let Json::Obj(fields) = item else {
                panic!("expected result object");
            };
            let Some(Json::Str(path)) = json_obj_get(fields, "path") else {
                panic!("missing path in result");
            };
            path.clone()
        })
        .collect()
}

#[test]
fn multilingual_sync_status_and_lang_order_ranking_end_to_end() {
    let bin = env!("CARGO_BIN_EXE_searchctl");
    let base = temp_workspace("full");
    let corpus = base.join("corpus");
    let index = base.join("index");
    std::fs::create_dir_all(&corpus).unwrap();
    std::fs::create_dir_all(&index).unwrap();

    // Two Portuguese (PT-BR) documents -> clear majority natural language.
    std::fs::write(
        corpus.join("pt_guia.md"),
        "# Arquitetura xenolith em Produção\n\n\
         Este guia técnico descreve configuração de implantação, métricas de desempenho, \
         recuperação de falhas críticas e controle no serviço xenolith distribuído.\n",
    )
    .unwrap();
    std::fs::write(
        corpus.join("pt_manual.md"),
        "# Manual Operacional do xenolith\n\n\
         Equipes brasileiras acompanham registros de auditoria e disponibilidade contínua \
         na indexação semântica e lexical mantida pelo serviço xenolith.\n",
    )
    .unwrap();

    // One English document containing the exact same shared keyword and comparable length.
    std::fs::write(
        corpus.join("en_guide.md"),
        "# Production xenolith Architecture\n\n\
         This technical guide describes deployment configuration, performance metrics, \
         failover recovery procedures, and reliable distributed control inside the xenolith platform.\n",
    )
    .unwrap();

    // Spanish, Japanese, Arabic, and Russian documents.
    std::fs::write(
        corpus.join("es_guia.md"),
        "# Arquitectura xenolith en Producción\n\n\
         Esta guía técnica explica la configuración de despliegue, la observabilidad, \
         las métricas de rendimiento y la recuperación ante fallos del servicio xenolith.\n",
    )
    .unwrap();
    std::fs::write(
        corpus.join("ja_notes.md"),
        "# xenolith 分散アーキテクチャ概要\n\n\
         この技術文書では、高可用性と低遅延を実現するためのインデックス構築、\
         障害復旧、メモリ管理、および日本語テキスト解析の設計について説明します。xenolith の運用手順。\n",
    )
    .unwrap();
    std::fs::write(
        corpus.join("ar_notes.md"),
        "# دليل تشغيل نظام xenolith\n\n\
         يوضح هذا المستند التقني إعدادات النشر ومراقبة الأداء واستعادة البيانات \
         وإدارة الذاكرة في منصة xenolith للتطبيقات الموزعة.\n",
    )
    .unwrap();
    std::fs::write(
        corpus.join("ru_notes.md"),
        "# Руководство по системе xenolith\n\n\
         Этот технический документ описывает настройку развёртывания, наблюдаемость, \
         показатели производительности и управление памятью в платформе xenolith.\n",
    )
    .unwrap();

    // Three Rust code files with lots of code syntax so Code stays isolated from natural majority.
    for i in 0..3 {
        std::fs::write(
            corpus.join(format!("code_{i}.rs")),
            format!(
                "pub struct Engine{i} {{ pub count: usize }}\n\
                 impl Engine{i} {{\n\
                     pub fn run(&mut self) -> Result<usize, ()> {{\n\
                         let value = self.count + 1;\n\
                         if value > 0 {{ return Ok(value); }}\n\
                         Err(())\n\
                     }}\n\
                 }}\n"
            ),
        )
        .unwrap();
    }

    // 1. Run `searchctl sync`
    let sync_out = Command::new(bin)
        .args([
            "sync",
            "--root",
            corpus.to_str().unwrap(),
            "--index",
            index.to_str().unwrap(),
        ])
        .output()
        .expect("run searchctl sync");
    assert!(
        sync_out.status.success(),
        "sync failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&sync_out.stdout),
        String::from_utf8_lossy(&sync_out.stderr)
    );

    // Verify `lang_profile.tsv` was written, excludes code from majority, and picks `pt`.
    let tsv_path = index.join("lang_profile.tsv");
    assert!(tsv_path.exists(), "lang_profile.tsv must exist after sync");
    let tsv = std::fs::read_to_string(&tsv_path).unwrap();
    let profile = LangProfile::decode_tsv(&tsv);
    assert_eq!(
        profile.majority(),
        Some(LangId::Pt),
        "PT should be detected majority; profile={profile:?}\ntsv={tsv}"
    );

    // 2. Run `searchctl status --index <idx> --json`
    let status_out = Command::new(bin)
        .args(["status", "--index", index.to_str().unwrap(), "--json"])
        .output()
        .expect("run searchctl status --json");
    assert!(
        status_out.status.success(),
        "status failed: stderr={}",
        String::from_utf8_lossy(&status_out.stderr)
    );
    let status_stdout = String::from_utf8_lossy(&status_out.stdout);
    let parsed_status = read_json(status_stdout.trim()).expect("valid status JSON");
    let Json::Obj(status_fields) = parsed_status else {
        panic!("expected JSON object from status: {status_stdout}");
    };
    let Some(Json::Obj(lang_obj)) = json_obj_get(&status_fields, "languages") else {
        panic!("missing languages object in status JSON: {status_stdout}");
    };
    let Some(Json::Str(majority)) = json_obj_get(lang_obj, "majority") else {
        panic!("missing languages.majority in status JSON: {status_stdout}");
    };
    assert_eq!(majority, "pt", "status JSON majority should be pt");

    // 3. Query with `--lang-order pt,en` vs `--lang-order en,pt`
    let pt_first_out = Command::new(bin)
        .args([
            "--lexical",
            "--index",
            index.to_str().unwrap(),
            "--lang-order",
            "pt,en",
            "--json",
            "xenolith",
        ])
        .output()
        .expect("search pt,en");
    assert!(
        pt_first_out.status.success(),
        "pt,en search failed: stderr={}",
        String::from_utf8_lossy(&pt_first_out.stderr)
    );
    let pt_first_paths = result_paths(&String::from_utf8_lossy(&pt_first_out.stdout));
    let pt_pos = pt_first_paths
        .iter()
        .position(|p| p.ends_with("pt_guia.md") || p.ends_with("pt_manual.md"))
        .expect("PT result present");
    let en_pos = pt_first_paths
        .iter()
        .position(|p| p.ends_with("en_guide.md"))
        .expect("EN result present");
    assert!(
        pt_pos < en_pos,
        "under pt,en PT must outrank EN: {pt_first_paths:?}"
    );

    let en_first_out = Command::new(bin)
        .args([
            "--lexical",
            "--index",
            index.to_str().unwrap(),
            "--lang-order",
            "en,pt",
            "--json",
            "xenolith",
        ])
        .output()
        .expect("search en,pt");
    assert!(
        en_first_out.status.success(),
        "en,pt search failed: stderr={}",
        String::from_utf8_lossy(&en_first_out.stderr)
    );
    let en_first_paths = result_paths(&String::from_utf8_lossy(&en_first_out.stdout));
    let en_pos2 = en_first_paths
        .iter()
        .position(|p| p.ends_with("en_guide.md"))
        .expect("EN result present");
    let pt_pos2 = en_first_paths
        .iter()
        .position(|p| p.ends_with("pt_guia.md") || p.ends_with("pt_manual.md"))
        .expect("PT result present");
    assert!(
        en_pos2 < pt_pos2,
        "under en,pt EN must outrank PT: {en_first_paths:?}"
    );

    // 4. Strict filter `--lang-order =ja` returns only Japanese hit(s).
    let ja_only_out = Command::new(bin)
        .args([
            "--lexical",
            "--index",
            index.to_str().unwrap(),
            "--lang-order",
            "=ja",
            "--json",
            "xenolith",
        ])
        .output()
        .expect("search =ja");
    assert!(
        ja_only_out.status.success(),
        "=ja search failed: stderr={}",
        String::from_utf8_lossy(&ja_only_out.stderr)
    );
    let ja_paths = result_paths(&String::from_utf8_lossy(&ja_only_out.stdout));
    assert!(
        !ja_paths.is_empty() && ja_paths.iter().all(|p| p.ends_with("ja_notes.md")),
        "strict =ja filter must return only ja_notes.md: {ja_paths:?}"
    );

    // 5. PT-BR morphological recall ("replicando" -> "replicação") + cross-lingual PT->EN ("autenticação e criptografia" -> "authentication and encryption").
    let tech_pt = corpus.join("pt_arquitetura.md");
    std::fs::write(
        &tech_pt,
        "# Arquitetura\n\nA replicação contínua entre nós vetoriais utiliza registro de transações persistente para tolerância a falhas.\n",
    )
    .unwrap();
    let tech_en = corpus.join("en_security.md");
    std::fs::write(
        &tech_en,
        "# Disk Security\n\nUser authentication and local segment encryption protect stored chunks.\n",
    )
    .unwrap();

    let resync_bin = Command::new(bin)
        .env("RGY_ANN_INDEX", "binary")
        .args([
            "sync",
            "--root",
            corpus.to_str().unwrap(),
            "--index",
            index.to_str().unwrap(),
        ])
        .output()
        .expect("resync with binary ann");
    assert!(
        resync_bin.status.success(),
        "binary sync failed: stderr={}",
        String::from_utf8_lossy(&resync_bin.stderr)
    );

    let morph_out = Command::new(bin)
        .args([
            "--hybrid",
            "--index",
            index.to_str().unwrap(),
            "--json",
            "replicando",
        ])
        .output()
        .expect("search replicando");
    assert!(
        morph_out.status.success(),
        "morph search failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&morph_out.stdout),
        String::from_utf8_lossy(&morph_out.stderr)
    );
    let morph_paths = result_paths(&String::from_utf8_lossy(&morph_out.stdout));
    assert!(
        morph_paths.iter().any(|p| p.ends_with("pt_arquitetura.md")),
        "morphological PT-BR query must find pt_arquitetura.md: {morph_paths:?}"
    );

    let cross_out = Command::new(bin)
        .args([
            "--hybrid",
            "--index",
            index.to_str().unwrap(),
            "--json",
            "autenticação e criptografia",
        ])
        .output()
        .expect("search cross-lingual");
    assert!(
        cross_out.status.success(),
        "cross search failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&cross_out.stdout),
        String::from_utf8_lossy(&cross_out.stderr)
    );
    let cross_paths = result_paths(&String::from_utf8_lossy(&cross_out.stdout));
    assert!(
        cross_paths.iter().any(|p| p.ends_with("en_security.md")),
        "cross-lingual PT->EN query must find en_security.md: {cross_paths:?}"
    );

    let _ = std::fs::remove_dir_all(&base);
}
