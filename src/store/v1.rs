//! State written by version 0.1.0, which kept titles, names and comment excerpts.
//!
//! None of that text is read. A message it had attempted is kept only as a request id to look up:
//! its empty text never matches a message composed now, so it can never be sent again.

use std::collections::BTreeMap;

use serde::Deserialize;
use uuid::Uuid;

use crate::domain::{BotId, Host, MrId, MrIid, MrLink, MrRef, NoteId, PipelineId, ProjectId};
use crate::orca::Handoff;
use crate::watch::{
    Alert, Known, NewComments, News, PendingAlert, ReviewRequestKind, ReviewState, WatchState,
};

use super::v3;

pub(super) const FORMAT_VERSION: u32 = 1;

#[derive(Deserialize)]
pub(super) struct State {
    authored: Known<v3::Authored>,
    reviews: Known<BTreeMap<MrId, ReviewState>>,
    outbox: Vec<Pending>,
}

#[derive(Deserialize)]
struct Pending {
    alert: AlertV1,
    attempt: Option<Attempt>,
}

#[derive(Deserialize)]
struct AlertV1 {
    mr: Mr,
    news: NewsV1,
}

#[derive(Deserialize)]
struct Mr {
    id: MrId,
    iid: MrIid,
    project_id: ProjectId,
    web_url: String,
}

#[derive(Deserialize)]
struct NewsV1 {
    review_request: Option<ReviewRequest>,
    comments: Comments,
    failed_pipeline: Option<Pipeline>,
}

#[derive(Deserialize)]
struct ReviewRequest {
    again: bool,
}

#[derive(Deserialize)]
struct Comments {
    total: usize,
    samples: Vec<Sample>,
}

#[derive(Deserialize)]
struct Sample {
    note: NoteId,
}

#[derive(Deserialize)]
struct Pipeline {
    id: PipelineId,
}

#[derive(Deserialize)]
struct Attempt {
    request_id: Uuid,
    bot: BotId,
}

impl State {
    pub(super) fn upgrade(self, host: &Host) -> WatchState {
        v3::State {
            authored: self.authored,
            reviews: self.reviews,
            merges: Known::No,
            outbox: self
                .outbox
                .into_iter()
                .map(|pending| pending.upgrade(host))
                .collect(),
        }
        .upgrade()
    }
}

impl Pending {
    fn upgrade(self, host: &Host) -> PendingAlert {
        let Mr {
            id,
            iid,
            project_id,
            web_url,
        } = self.alert.mr;
        let news = self.alert.news;
        PendingAlert {
            alert: Alert {
                mr: MrRef {
                    id,
                    iid,
                    project_id,
                    link: MrLink::parse(&web_url, host, iid),
                },
                news: News {
                    review_request: news.review_request.map(|request| {
                        if request.again {
                            ReviewRequestKind::Again
                        } else {
                            ReviewRequestKind::First
                        }
                    }),
                    comments: NewComments {
                        total: news.comments.total,
                        notes: news
                            .comments
                            .samples
                            .into_iter()
                            .map(|one| one.note)
                            .collect(),
                    },
                    failed_pipeline: news.failed_pipeline.map(|pipeline| pipeline.id),
                    ..News::default()
                },
                followed: false,
            },
            attempt: self.attempt.map(|attempt| Handoff {
                request_id: attempt.request_id,
                bot: attempt.bot,
                subject: String::new(),
                body: String::new(),
            }),
        }
    }
}
