// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use serde_json::{json, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

const ZONE: &str = "0123456789abcdef0123456789abcdef";
const ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const TOKEN: &str = "fixture-secret-never-in-errors";
const HOST: &str = "app.example.org";
const NAME: &str = "_acme-challenge.app.example.org";
const OP: &str = "abcd1234-89ab-4cde-8123-0123456789ab";
const VALUE: &str = "0123456789abcdef0123456789abcdef01234567-_A";

fn owned() -> Value {
    json!({"id": ID, "type": "TXT", "name": NAME, "comment": format!("jewel:{OP}"), "content": VALUE})
}

fn foreign() -> Value {
    json!({"id": OTHER, "type": "TXT", "name": NAME, "comment": null, "content": VALUE})
}

fn listing(records: Vec<Value>) -> Value {
    json!({"success": true, "errors": [], "result_info": {
        "page": 1, "per_page": PAGE_SIZE, "count": records.len(),
        "total_count": records.len(), "total_pages": 1
    }, "result": records})
}

fn ok(body: impl ToString) -> String {
    let body = body.to_string();
    format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

fn paged(number: usize, record: Value) -> String {
    let mut page = listing(vec![record]);
    page["result_info"] =
        json!({"page": number, "per_page": 1, "count": 1, "total_count": 2, "total_pages": 2});
    ok(page)
}

enum Step {
    Post,
    Get(usize),
    Delete,
}
use Step::*;

// Run the real client and the scripted TCP peer together. An empty response
// closes the socket after reading the complete request, simulating a lost ACK.
async fn run(script: Vec<(Step, String)>) -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/client/v4", listener.local_addr().unwrap());
    let client = Client::fixture(ZONE, TOKEN, &base).unwrap();
    let create = matches!(script.first(), Some((Post, _)));
    let path = format!("/client/v4/zones/{ZONE}/dns_records");
    let mut script = script.into_iter();
    let result = tokio::select! {
        result = async {
            if create {
                client.create(HOST, OP, VALUE).await
            } else {
                client.cleanup(HOST, OP, VALUE).await
            }
        } => result,
        () = async {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (step, reply) = script.next().expect("unexpected request or retry");
                let mut headers = Vec::new();
                while !headers.ends_with(b"\r\n\r\n") {
                    headers.push(stream.read_u8().await.unwrap());
                }
                let headers = String::from_utf8(headers).unwrap();
                let mut lines = headers.lines();
                let target = match step {
                    Post => format!("POST {path}"),
                    Get(page) => format!("GET {path}?type=TXT&name={NAME}&page={page}&per_page={PAGE_SIZE}"),
                    Delete => format!("DELETE {path}/{ID}"),
                };
                assert_eq!(lines.next().unwrap(), format!("{target} HTTP/1.1"));
                let mut length = 0;
                let mut auth = 0;
                for (key, value) in lines.filter_map(|line| line.split_once(": ")) {
                    if key.eq_ignore_ascii_case("authorization") {
                        assert!(value == format!("Bearer {TOKEN}"));
                        auth += 1;
                    }
                    if key.eq_ignore_ascii_case("content-length") {
                        length = value.parse::<usize>().unwrap();
                    }
                }
                assert_eq!(auth, 1);
                if matches!(step, Post) {
                    let mut body = vec![0; length];
                    stream.read_exact(&mut body).await.unwrap();
                    let mut expected = owned();
                    expected.as_object_mut().unwrap().remove("id");
                    expected["ttl"] = json!(60);
                    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), expected);
                } else {
                    assert_eq!(length, 0);
                }
                let _ = stream.write_all(reply.as_bytes()).await;
            }
        } => unreachable!(),
    };
    assert!(script.next().is_none(), "missing expected request");
    result
}

#[tokio::test]
async fn fixed_endpoint_and_invalid_inputs() {
    let client = Client::new(ZONE, TOKEN).unwrap();
    assert_eq!(
        client.records,
        format!("https://api.cloudflare.com/client/v4/zones/{ZONE}/dns_records")
    );
    assert!(!format!("{:?}", client.http).contains(TOKEN));
    for base in [
        "http://localhost:8080/client/v4",
        "https://127.0.0.1:8080/client/v4",
        "http://127.0.0.1:0/client/v4",
        "http://127.0.0.1:8080@invalid.test/client/v4",
        "http://127.0.0.1:8080/client/v4?x",
        "http://127.0.0.1:8080/other",
    ] {
        assert!(Client::fixture(ZONE, TOKEN, base).is_err());
    }
    assert!(Client::new("../x", TOKEN).is_err());
    assert!(Client::new(ZONE, "bad\r\ntoken").is_err());
    assert!(Challenge::new("*.example.org", OP, VALUE).is_err());
    assert!(Challenge::new(HOST, "not-a-uuid", VALUE).is_err());
    assert!(Challenge::new(HOST, OP, "\"other\"").is_err());
}

#[tokio::test]
async fn lost_receipts_are_reconciled_once_and_other_txt_is_preserved() {
    let mut record = owned();
    record["content"] = json!(format!("\"{VALUE}\""));
    run(vec![
        (Post, String::new()),
        (Get(1), paged(1, foreign())),
        (Get(2), paged(2, record)),
    ])
    .await
    .unwrap();
    run(vec![
        (Get(1), ok(listing(vec![owned(), foreign()]))),
        (Delete, String::new()),
        (Get(1), ok(listing(vec![foreign()]))),
    ])
    .await
    .unwrap();
    run(vec![(Get(1), ok(listing(vec![foreign()])))])
        .await
        .unwrap();
    let mut empty = listing(vec![]);
    empty["result_info"]["total_pages"] = json!(0);
    run(vec![(Get(1), ok(empty))]).await.unwrap();
}

#[tokio::test]
async fn write_receipt_is_insufficient_and_redirects_are_never_followed() {
    let receipt = ok(json!({"success": true, "result": owned()}));
    let redirect =
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: /elsewhere\r\nContent-Length: 0\r\n\r\n";
    for post in [receipt.clone(), redirect.to_owned(), String::new()] {
        assert!(
            run(vec![(Post, post), (Get(1), ok(listing(vec![foreign()])))])
                .await
                .is_err()
        );
    }
    for delete in [receipt, String::new()] {
        assert!(run(vec![
            (Get(1), ok(listing(vec![owned()]))),
            (Delete, delete),
            (Get(1), ok(listing(vec![owned()]))),
        ])
        .await
        .is_err());
    }
    assert!(run(vec![(Get(1), redirect.to_owned())]).await.is_err());
}

#[tokio::test]
async fn ambiguous_ownership_never_deletes_even_across_pages() {
    for (field, value) in [
        ("name", "_acme-challenge.other.example.org"),
        ("type", "CNAME"),
        ("content", "different"),
        ("content", &format!("\"{VALUE}\" \"\"")),
        ("id", "../../records"),
        ("id", "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"),
    ] {
        let mut conflict = owned();
        conflict[field] = json!(value);
        assert!(run(vec![(Get(1), ok(listing(vec![conflict])))])
            .await
            .is_err());
    }
    let mut duplicate = owned();
    duplicate["id"] = json!(OTHER);
    for other in [owned(), duplicate] {
        assert!(
            run(vec![(Get(1), paged(1, owned())), (Get(2), paged(2, other))])
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn inconsistent_unbounded_or_failed_responses_cannot_authorize_cleanup() {
    let mut excessive = listing(vec![owned()]);
    excessive["result_info"]["total_pages"] = json!(MAX_PAGES + 1);
    let mut incomplete = listing(vec![owned()]);
    incomplete["result_info"]["total_count"] = json!(2);
    let mut failed = listing(vec![]);
    failed["success"] = json!(false);
    failed["errors"] = json!([{"message": TOKEN}]);
    let duplicate = listing(vec![])
        .to_string()
        .replace("\"success\":true", "\"success\":false,\"success\":true");
    let too_large = format!("{}{}", listing(vec![]), " ".repeat(MAX_BYTES));
    for reply in [
        ok(excessive),
        ok(incomplete),
        ok(failed),
        ok(duplicate),
        ok(TOKEN),
        ok(json!({"success":true,"result":[]})),
        format!("HTTP/1.1 403 Forbidden\r\nConnection: close\r\n\r\n{TOKEN}"),
        ok(&too_large),
        format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{too_large}\r\n0\r\n\r\n",
            too_large.len()
        ),
    ] {
        let error = run(vec![(Get(1), reply)]).await.unwrap_err();
        let diagnostic = format!("{error:?}");
        for secret in [TOKEN, ZONE, OP, VALUE] {
            assert!(!diagnostic.contains(secret));
        }
    }
}
