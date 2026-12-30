//! The Docling client across two clients in one process (REQ-112, TC-112).
//!
//! The IMAP Rinnsal runs a conversion client on its sync task and another on
//! its fetch task. One file is in flight per process, so a call on one client
//! waits while a task the other client opened is still running.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use hausteich_rinnsal::conversion::{ConversionKind, ConversionRequest, Converter};
use hausteich_rinnsal::docling::DoclingConverter;
use hausteich_rinnsal::DoclingConfig;

const KEY: &str = "synthetic-docling-key";
const FIFTEEN_WORDS: &str =
    "eins zwei drei vier fünf sechs sieben acht neun zehn elf zwölf dreizehn vierzehn fünfzehn";

/// How many conversions the stand-in has opened and not yet finished, and
/// whether two of them were ever open at the same time.
#[derive(Default)]
struct Overlap {
    open: AtomicUsize,
    overlapped: AtomicUsize,
}

impl Overlap {
    fn note_open(&self) {
        if self.open.fetch_add(1, Ordering::SeqCst) > 0 {
            self.overlapped.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn note_finished(&self) {
        self.open.fetch_sub(1, Ordering::SeqCst);
    }

    fn overlapped(&self) -> bool {
        self.overlapped.load(Ordering::SeqCst) > 0
    }
}

/// A docling-serve stand-in: submission, polls and the result. A submitted
/// task stays open until its result is read, so a second submit that arrives
/// before that is a second file in flight.
fn start_mock(overlap: Arc<Overlap>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock docling");
    let addr = listener.local_addr().expect("mock address");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let overlap = Arc::clone(&overlap);
            std::thread::spawn(move || {
                let _ = serve(&mut stream, &overlap);
            });
        }
    });
    format!("http://{addr}")
}

fn serve(stream: &mut std::net::TcpStream, overlap: &Overlap) -> std::io::Result<()> {
    // One request per connection; the client closes after each answer.
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte)? == 0 {
            return Ok(());
        }
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).to_string();
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or_default().to_string();
    let mut length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body)?;

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default();
    let answer = match (method, path) {
        ("POST", "/v1/convert/file/async") => {
            overlap.note_open();
            r#"{"task_id":"task-1","task_type":"convert","task_status":"pending"}"#.to_string()
        }
        // The first poll after a submit still runs; the second finishes. A
        // client therefore holds the queue across at least one poll.
        ("GET", "/v1/status/poll/task-1") => {
            let polls = POLLS.fetch_add(1, Ordering::SeqCst) + 1;
            let status = if polls % 2 == 1 { "pending" } else { "success" };
            format!(r#"{{"task_id":"task-1","task_type":"convert","task_status":"{status}"}}"#)
        }
        ("GET", "/v1/result/task-1") => {
            overlap.note_finished();
            let document = serde_json::json!({
                "document": {
                    "json_content": {"name": "doc"},
                    "text_content": FIFTEEN_WORDS
                },
                "status": "success",
                "processing_time": 0.1
            });
            document.to_string()
        }
        _ => r#"{"detail":"not found"}"#.to_string(),
    };
    let write = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
        answer.len()
    );
    stream.write_all(write.as_bytes())?;
    stream.flush()
}

/// Polls answered so far, shared by every connection of one stand-in.
static POLLS: AtomicUsize = AtomicUsize::new(0);

fn converter(url: &str) -> DoclingConverter {
    DoclingConverter::new(&DoclingConfig {
        url: url.to_string(),
        api_key: KEY.to_string(),
    })
    .expect("converter")
}

/// A minimal single-page PDF, enough for a one-page budget.
fn one_page_pdf() -> Vec<u8> {
    let mut pdf = String::from("%PDF-1.4\n");
    let objects = [
        "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
        "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n",
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n",
    ];
    let mut offsets = Vec::new();
    for object in objects {
        offsets.push(pdf.len());
        pdf.push_str(object);
    }
    let xref = pdf.len();
    pdf.push_str(&format!("xref\n0 {}\n", offsets.len() + 1));
    pdf.push_str("0000000000 65535 f \n");
    for offset in &offsets {
        pdf.push_str(&format!("{offset:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        offsets.len() + 1
    ));
    pdf.into_bytes()
}

// TC-112, REQ-112: documents and pictures share one queue in the process. A
// second client's picture call waits while the first client's document
// conversion is open.
#[tokio::test]
async fn two_clients_in_one_process_share_the_docling_queue() {
    let overlap = Arc::new(Overlap::default());
    let url = start_mock(Arc::clone(&overlap));
    let first = converter(&url);
    let second = converter(&url);
    let document = one_page_pdf();

    let (document_answer, picture_answer) = tokio::join!(
        first.convert(ConversionRequest {
            kind: ConversionKind::Document,
            name: "offer.pdf",
            media_type: "application/pdf",
            bytes: &document,
            budget_seconds: 60,
        }),
        second.convert(ConversionRequest {
            kind: ConversionKind::Picture,
            name: "scan.png",
            media_type: "image/png",
            bytes: b"not really a picture",
            budget_seconds: 60,
        }),
    );

    let document = document_answer.expect("the document is delivered");
    assert!(
        document.text.contains("\"name\":\"doc\""),
        "the document text is the json_content: {}",
        document.text
    );
    let picture = picture_answer.expect("the picture is delivered");
    assert_eq!(picture.text, FIFTEEN_WORDS);
    assert!(
        !overlap.overlapped(),
        "a second file started while the first conversion was open"
    );
}
