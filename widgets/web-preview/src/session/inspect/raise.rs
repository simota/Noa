use serde_json::{Value, json};

use super::super::host::not_drawn;
use super::trial::SCROLL;
use super::{
    Inquiry, LOOKS_AT_A_MOVING_PAGE, Look, Looked, Picture, Scrolled, SessionsOfFrames,
    describe_element, is_an_end,
};
use crate::error::{Error, ErrorCode, Result};
use crate::model::{ElementInfo, Target};

fn is_moving() -> Error {
    Error::new(
        ErrorCode::Conflict,
        "この要素かページが動き続けているため、注釈を付けていません。止まってからもう一度実行してください",
    )
}

async fn bring_into_view(look: &Look, target: &Target) -> Result<()> {
    if !matches!(target, Target::Selector(_)) {
        return Ok(());
    }
    let node = look.find(target, None).await?.node;
    let scrolled = look
        .call("DOM.scrollIntoViewIfNeeded", json!({"nodeId": node}))
        .await;
    match scrolled {
        Err(error) if !is_an_end(&error) => Err(not_drawn()),
        scrolled => scrolled.map(drop),
    }
}

/// Takes the picture between two looks that agree, so that the box is where the picture shows
/// the element.
async fn photograph(look: &Look, target: &Target, sessions: &SessionsOfFrames) -> Result<Looked> {
    let see = async || -> Result<(Value, ElementInfo)> {
        let metrics = look.call("Page.getLayoutMetrics", json!({})).await?;
        let (look, target) = (look.clone(), target.clone());
        let (element, _) = describe_element(look, target, None, sessions.clone()).await?;
        Ok((metrics, element))
    };
    let mut before = see().await?;
    for _ in 0..LOOKS_AT_A_MOVING_PAGE {
        let png = json!({"format": "png"});
        let picture = look.call("Page.captureScreenshot", png).await?;
        let (metrics, element) = see().await?;
        let stands_still = Scrolled::in_metrics(&metrics) == Scrolled::in_metrics(&before.0)
            && (element.rect, &element.selector) == (before.1.rect, &before.1.selector);
        if stands_still {
            return Ok(Looked {
                element,
                place: None,
                taken: Some(Picture { metrics, picture }),
            });
        }
        before = (metrics, element);
    }
    Err(is_moving())
}

/// Describes an element and photographs it on the running page. The page is afterwards scrolled
/// as it was: somebody may be reading it.
pub(in crate::session) fn point_out(
    target: Target,
    frame: String,
    sessions: SessionsOfFrames,
) -> Inquiry<Looked> {
    Inquiry::new(|look| async move {
        let from = look.scroll().await?;
        let seen = match bring_into_view(&look, &target).await {
            Ok(()) => photograph(&look, &target, &sessions).await,
            Err(error) => Err(error),
        };
        if !matches!(&seen, Err(error) if is_an_end(error)) {
            let back = json!([{"value": [from.x, from.y]}]);
            let _ = look.run_in(&frame, SCROLL, back).await;
        }
        seen
    })
}
