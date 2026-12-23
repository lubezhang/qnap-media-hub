use super::*;

    #[test]
    fn strips_html_and_entities() {
        assert_eq!(
            strip_html_tags("<p><b>Walter</b> &amp; Jesse&#39;s story.</p>"),
            "Walter & Jesse's story."
        );
    }

    #[test]
    fn rewrites_imdb_poster_thumb() {
        assert_eq!(
            imdb_thumb_url("https://m.media-amazon.com/images/M/abc._V1_.jpg"),
            "https://m.media-amazon.com/images/M/abc._V1_UX500_.jpg"
        );
    }

    #[test]
    fn identifies_public_ids() {
        assert!(is_public_id("imdb:tt10627720"));
        assert!(is_public_id("tvmaze:169"));
        assert!(is_public_id("tt0133093"));
        assert!(!is_public_id("27205"));
        assert_eq!(normalize_imdb_id("imdb:tt10627720").unwrap(), "tt10627720");
    }

    #[test]
    fn parses_zh_wikipedia_nezha_voice_cast_and_infobox() {
        let wikitext = r#"
{{电影信息框
| 片名 = 哪吒之魔童降世
| 导演 = [[饺子 (导演)|饺子]]
| 编剧 = {{普通列表|
* 饺子
* 易巧
* 魏芸芸
}}
| 片长 = 110分钟
| 制片商 = {{普通列表|
* [[光线影业|北京光线影业有限公司]]
* 可可豆動畫
}}
}}
== 配音员 ==
*[[吕艳婷]]（普通话）；[[馮詠恩]]（粤语） 声演 儿童[[哪吒]]
**[[囧森瑟夫]]（普通话）；[[何偉誠]]（粤语） 声演 少年哪吒
*[[瀚墨]]（普通话）；[[簡懷甄]]（粤语）声演 [[敖丙]]
*[[陈浩 (配音员)|陈浩]]（普通话）；[[袁德基]]（粤语） 声演 [[李靖 (神话人物)|李靖]]
*绿绮（普通话）；[[錢惠玲]]（粤语） 声演 [[殷氏 (封神演義)|殷夫人]]
*[[张珈铭]]（普通话） 声演 [[太乙救苦天尊|太乙真人]]
== 制作 ==
"#;
        let parsed = parse_wikipedia_credits(wikitext);
        assert_eq!(parsed.runtime_minutes, Some(110));
        assert!(parsed.studios.iter().any(|s| s.contains("北京光线影业")));
        let actors: Vec<&WikiPersonEntry> = parsed
            .people
            .iter()
            .filter(|p| p.person.person_type == "Actor")
            .collect();
        assert_eq!(actors.len(), 6);
        assert_eq!(actors[0].person.name, "吕艳婷");
        assert_eq!(actors[0].wiki_title.as_deref(), Some("吕艳婷"));
        assert_eq!(actors[0].person.role.as_deref(), Some("儿童哪吒"));
        assert_eq!(actors[2].person.name, "瀚墨");
        assert_eq!(actors[2].person.role.as_deref(), Some("敖丙"));
        assert_eq!(actors[3].person.name, "陈浩");
        assert_eq!(actors[3].wiki_title.as_deref(), Some("陈浩 (配音员)"));
        assert_eq!(actors[3].person.role.as_deref(), Some("李靖"));
        assert_eq!(actors[5].person.name, "张珈铭");
        assert_eq!(actors[5].person.role.as_deref(), Some("太乙真人"));

        let directors: Vec<&WikiPersonEntry> = parsed
            .people
            .iter()
            .filter(|p| p.person.person_type == "Director")
            .collect();
        assert_eq!(directors.len(), 1);
        assert_eq!(directors[0].person.name, "饺子");
        assert_eq!(directors[0].wiki_title.as_deref(), Some("饺子 (导演)"));
    }

    #[test]
    fn parses_en_wikipedia_voice_cast_and_wikitable() {
        let en_wiki = r#"
== Voice cast ==
=== Mandarin Chinese ===
* Lü Yanting as child [[Nezha|Ne Zha]], son of Li Jing
* Han Mo as [[Ao Bing]], the Dragon King's third son
== Reception ==
"#;
        let parsed = parse_wikipedia_credits(en_wiki);
        assert_eq!(parsed.people.len(), 2);
        assert_eq!(parsed.people[0].person.name, "Lü Yanting");
        assert_eq!(parsed.people[0].person.role.as_deref(), Some("child Ne Zha"));
        assert_eq!(parsed.people[1].person.name, "Han Mo");
        assert_eq!(parsed.people[1].person.role.as_deref(), Some("Ao Bing"));

        let table_wiki = r#"
== 演员表 ==
{| class="wikitable"
! 演员 !! 角色
|-
| [[张三]] || 男主角
|-
| [[李四]] || 女主角
|}
"#;
        let parsed_tbl = parse_wikipedia_credits(table_wiki);
        assert_eq!(parsed_tbl.people.len(), 2);
        assert_eq!(parsed_tbl.people[0].person.name, "张三");
        assert_eq!(parsed_tbl.people[0].person.role.as_deref(), Some("男主角"));
        assert_eq!(parsed_tbl.people[1].person.name, "李四");
    }

    #[test]
    fn filters_unrelated_wiki_descriptions() {
        assert!(is_unrelated_wiki_description("中国工程院院士、力学专家"));
        assert!(is_unrelated_wiki_description("大型咸水海洋水体"));
        assert!(is_unrelated_wiki_description("Chinese physicist and educator"));
        assert!(!is_unrelated_wiki_description("中国大陆配音员"));
        assert!(!is_unrelated_wiki_description("2019年动画电影导演"));
    }

    #[test]
    fn picks_exact_bangumi_subject_and_rejects_sequel() {
        let data = vec![
            serde_json::json!({
                "id": 383308,
                "type": 2,
                "name": "哪吒之魔童闹海",
                "name_cn": "哪吒之魔童闹海",
                "date": "2025-01-29"
            }),
            serde_json::json!({
                "id": 231261,
                "type": 2,
                "name": "哪吒之魔童降世",
                "name_cn": "哪吒之魔童降世",
                "date": "2019-07-26"
            }),
            serde_json::json!({
                "id": 999999,
                "type": 2,
                "name": "哪吒之魔童降世",
                "name_cn": "哪吒之魔童降世",
                "date": "2025-01-01"
            }),
        ];
        assert_eq!(
            pick_exact_bangumi_subject_id(&data, "哪吒之魔童降世", Some("Ne Zha"), Some(2019)),
            Some(231261)
        );
        assert_eq!(
            pick_exact_bangumi_subject_id(&data, "不存在的电影", None, Some(2019)),
            None
        );
    }

