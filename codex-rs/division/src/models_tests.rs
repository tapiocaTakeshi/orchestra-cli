use super::*;
use crate::orchestrate::CommandPolicy;
use pretty_assertions::assert_eq;

fn model(id: &str, name: &str, provider: &str) -> DivisionModel {
    DivisionModel {
        id: id.to_string(),
        name: name.to_string(),
        provider: provider.to_string(),
    }
}

#[test]
fn lists_text_models_only() {
    let value = serde_json::json!({ "providers": [
        { "id": "xai", "displayName": "xAI", "models": [
            { "modelId": "grok-4.7", "displayName": "Grok 4.7" },
            { "modelId": "grok-imagine-video" },
            { "modelId": "grok-build-0.1", "displayName": " " },
            { "modelId": "" },
        ] },
        { "id": "kling", "displayName": "Kling", "models": [{ "modelId": "kling-v3" }] },
        { "id": "empty", "displayName": "Empty" },
    ] });
    let models = parse_models(&value);
    assert_eq!(
        models,
        vec![
            model("grok-4.7", "Grok 4.7", "xAI"),
            model("grok-build-0.1", "grok-build-0.1", "xAI"),
        ]
    );
    assert_eq!(find_model(&models, "GROK-4.7"), Some(&models[0]));
    assert_eq!(find_model(&models, "grok 4.7"), Some(&models[0]));
    assert_eq!(find_model(&models, "grok"), None);
}

#[test]
fn saves_loads_and_clears_the_selected_model() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(load_selected_model(dir.path()).unwrap(), None);
    save_selected_model(dir.path(), None).unwrap();
    let chosen = model("grok-4.7", "Grok 4.7", "xAI");
    save_selected_model(dir.path(), Some(&chosen)).unwrap();
    assert_eq!(load_selected_model(dir.path()).unwrap(), Some(chosen));
    save_selected_model(dir.path(), None).unwrap();
    assert_eq!(load_selected_model(dir.path()).unwrap(), None);
}

#[test]
fn input_keeps_the_latest_turns_in_order() {
    let turn = |n: usize| ModelTurn {
        request: format!("request-{n}"),
        answer: "x".repeat(10_000),
    };
    let input = model_input("now", "WORKSPACE", &(0..9).map(turn).collect::<Vec<_>>());
    assert!(input.starts_with("WORKSPACE"));
    assert!(input.ends_with("## 依頼\n\nnow"));
    assert!(!input.contains("request-3"));
    let position = |text: &str| input.find(text).unwrap();
    assert!(position("request-4") < position("request-8"));
}

#[derive(Default)]
struct Recorder(Vec<RunEvent>);

impl RunObserver for Recorder {
    fn event(&mut self, event: RunEvent) {
        self.0.push(event);
    }
}

#[test]
fn a_model_run_calls_generate_once_and_applies_its_files() {
    let dir = tempfile::tempdir().unwrap();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let worker = std::thread::spawn(move || {
        let mut request = server.recv().unwrap();
        let mut body = String::new();
        request.as_reader().read_to_string(&mut body).unwrap();
        let url = request.url().to_string();
        let answer = "Done.\n```txt:hello.txt\nhi\n```\n```bash\nexit 3\n```\n";
        let events = format!(
            "event: start\ndata: {{\"type\":\"start\",\"model\":\"grok-4.7\"}}\n\nevent: thinking\ndata: {{\"type\":\"thinking\",\"text\":\"hmm\"}}\n\nevent: chunk\ndata: {}\n\nevent: done\ndata: {{\"type\":\"done\",\"status\":\"success\"}}\n\n",
            serde_json::json!({ "type": "chunk", "text": answer })
        );
        let header = "Content-Type: text/event-stream"
            .parse::<tiny_http::Header>()
            .unwrap();
        request
            .respond(tiny_http::Response::from_string(events).with_header(header))
            .unwrap();
        (
            url,
            serde_json::from_str::<serde_json::Value>(&body).unwrap(),
        )
    });
    let options = RunOptions {
        api_base_url: format!("http://127.0.0.1:{port}"),
        token: "t".to_string(),
        project_id: String::new(),
        workspace: dir.path().to_path_buf(),
        input: "say hi".to_string(),
        apply_changes: true,
        commands: CommandPolicy::Run,
    };
    let history = [ModelTurn {
        request: "earlier".to_string(),
        answer: "reply".to_string(),
    }];
    let mut recorder = Recorder::default();
    let summary = run_model_blocking(
        &options,
        &model("grok-4.7", "Grok 4.7", "xAI"),
        &history,
        &mut recorder,
    )
    .unwrap();

    let (url, body) = worker.join().unwrap();
    assert_eq!(url, "/api/generate/stream");
    assert_eq!(body["provider"], "grok-4.7");
    assert!(body.get("projectId").is_none());
    let input = body["input"].as_str().unwrap();
    assert!(input.contains("earlier") && input.contains("reply") && input.contains("say hi"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("hello.txt"))
            .unwrap()
            .trim(),
        "hi"
    );
    assert_eq!((summary.steps, summary.failed_steps), (1, 0));
    assert_eq!(summary.failed_commands(), 1);
    assert!(summary.answer.contains("失敗 (exit 3)"));
    assert!(
        !recorder
            .0
            .iter()
            .any(|event| matches!(event, RunEvent::Text(text) if text.contains("hmm")))
    );
}
