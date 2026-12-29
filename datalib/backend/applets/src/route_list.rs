//! Every route of an applet a person and an agent both call (the contacts
//! app, the Annotations app), registered together with what it says about
//! itself, so what `GET /` and `--help` list is what the router serves.

use axum::{
    handler::Handler,
    response::Json,
    routing::{get, on, MethodFilter},
    Router,
};
use serde::Serialize;
use serde_json::json;
use strum::{IntoStaticStr, VariantArray};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, IntoStaticStr)]
#[serde(rename_all = "UPPERCASE")]
#[strum(serialize_all = "UPPERCASE")]
pub(crate) enum Verb {
    Get,
    Post,
    Put,
    Delete,
}

impl Verb {
    /// The verb a request is answered under; `HEAD` is answered as `GET`.
    pub(crate) fn of_request(method: &axum::http::Method) -> Option<Self> {
        use axum::http::Method;
        match *method {
            Method::GET | Method::HEAD => Some(Verb::Get),
            Method::POST => Some(Verb::Post),
            Method::PUT => Some(Verb::Put),
            Method::DELETE => Some(Verb::Delete),
            _ => None,
        }
    }

    fn filter(self) -> MethodFilter {
        match self {
            Verb::Get => MethodFilter::GET,
            Verb::Post => MethodFilter::POST,
            Verb::Put => MethodFilter::PUT,
            Verb::Delete => MethodFilter::DELETE,
        }
    }
}

/// What a call to a route means, which an agent has to know before it makes
/// one: the store writes down who said so by which route was called.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, IntoStaticStr, VariantArray)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub(crate) enum RouteKind {
    Read,
    Propose,
    Person,
}

impl RouteKind {
    fn means(self) -> &'static str {
        match self {
            RouteKind::Read => "Changes nothing.",
            RouteKind::Propose => {
                "An agent's way to write: recorded under the agent's name, and waits for a \
                 person to confirm it."
            }
            RouteKind::Person => {
                "What the app's buttons call: recorded as the person's own decision, final, \
                 with no review. An agent calls one only when the person asked for that very \
                 change."
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Route {
    pub method: Verb,
    pub path: &'static str,
    pub kind: RouteKind,
    pub does: &'static str,
}

const AUTH: &str =
    "Through datalib-http, with `Authorization: Bearer <data_root>/system/api-token`.";

/// What an applet says about itself at the top of its route list.
#[derive(Debug, Clone, Copy)]
pub(crate) struct About {
    pub about: &'static str,
    pub mount: &'static str,
    pub for_agents: &'static str,
    pub guide: &'static str,
}

pub(crate) struct Api<S> {
    router: Router<S>,
    routes: Vec<Route>,
    about: About,
}

impl<S: Clone + Send + Sync + 'static> Api<S> {
    pub(crate) fn new(about: About) -> Self {
        Api {
            router: Router::new(),
            routes: Vec::new(),
            about,
        }
    }

    pub(crate) fn add<H, T>(
        mut self,
        method: Verb,
        path: &'static str,
        kind: RouteKind,
        does: &'static str,
        handler: H,
    ) -> Self
    where
        H: Handler<T, S>,
        T: 'static,
    {
        self.router = self.router.route(path, on(method.filter(), handler));
        self.routes.push(Route {
            method,
            path,
            kind,
            does,
        });
        self
    }

    /// The routes that are [`RouteKind::Read`], and `GET /`, for the gate of
    /// a read-only library.
    pub(crate) fn reads(&self) -> crate::gate::Reads {
        std::iter::once((Verb::Get, "/"))
            .chain(
                self.routes
                    .iter()
                    .filter(|r| r.kind == RouteKind::Read)
                    .map(|r| (r.method, r.path)),
            )
            .collect()
    }

    /// The router, with `GET /` answering the list of everything added.
    pub(crate) fn into_router(self) -> Router<S> {
        let answer = about(self.about, &self.routes);
        self.router.route(
            "/",
            get(move || {
                let answer = answer.clone();
                async move { Json(answer) }
            }),
        )
    }

    /// The same list as `GET /`, for `--help`, where there is no server
    /// to ask.
    pub(crate) fn help_text(&self) -> String {
        help_text(self.about, &self.routes)
    }

    #[cfg(test)]
    pub(crate) fn routes(&self) -> &[Route] {
        &self.routes
    }
}

fn about(a: About, routes: &[Route]) -> serde_json::Value {
    let kinds: serde_json::Map<String, serde_json::Value> = RouteKind::VARIANTS
        .iter()
        .map(|k| {
            let name: &'static str = k.into();
            (name.to_string(), json!(k.means()))
        })
        .collect();
    json!({
        "about": a.about,
        "mount": a.mount,
        "auth": AUTH,
        "for_agents": a.for_agents,
        "handles": datalib_handle::SPELLING,
        "guide": a.guide,
        "kinds": kinds,
        "routes": routes,
    })
}

fn help_text(a: About, routes: &[Route]) -> String {
    let mut out = format!(
        "{}\n\nServed under {}\n{AUTH}\n{}\nThe handles: {}.\nThe guide: \
         `{}`. `GET /` on the running applet answers this list as JSON.\n",
        a.about,
        a.mount,
        a.for_agents,
        datalib_handle::SPELLING,
        a.guide
    );
    for &kind in RouteKind::VARIANTS {
        let name: &'static str = kind.into();
        out.push_str(&format!("\nRoutes that are `{name}`. {}\n", kind.means()));
        for r in routes.iter().filter(|r| r.kind == kind) {
            let method: &'static str = r.method.into();
            out.push_str(&format!("  {method} {}\n      {}\n", r.path, r.does));
        }
    }
    out
}
