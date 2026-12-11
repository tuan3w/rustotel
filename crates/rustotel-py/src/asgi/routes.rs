// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! The route of a request for the FastAPI and Starlette span names (`_get_route_details`).
//!
//! The stock functions ask every top-level route whether it matches (`route.matches(scope)`) and
//! take the first full match, else the last partial one. With hundreds of routes that scan costs
//! more than the rest of the instrumentation. A route can only match when the request path starts
//! with the literal prefix of its `path_format`, so the routes are indexed by that prefix and
//! only the possible candidates are asked, in their original order: the answer is the same.
//!
//! The index is rebuilt when `app.routes` changes: another list object, another length, or an item
//! that is neither the indexed object nor equal to it (`list ==` of a snapshot, identity first; two
//! routes that are `==` have the same path, endpoint and methods, hence the same name). Routes of an unknown class, or any app on a FastAPI that nests routers
//! (`effective_route_contexts`), are not indexed: those use the stock function.

use super::api::api;
use crate::sync::MutexExt;
use pyo3::exceptions::PyAttributeError;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString};
use rustotel_http::{Prefix, RouteIndex};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Flavor {
    /// `opentelemetry.instrumentation.fastapi`: `Route.matches` for `Route` instances.
    FastApi,
    /// `opentelemetry.instrumentation.starlette`: `route.matches`.
    Starlette,
}

/// What a [`Native`] route is matched against: the scope, its `type` and `path`, and the text of
/// the path when it is a plain `str`.
#[derive(Clone, Copy)]
struct Target<'a, 'py> {
    scope: &'a Bound<'py, PyDict>,
    scope_type: &'a Bound<'py, PyAny>,
    path: &'a Bound<'py, PyAny>,
    path_text: Option<&'a str>,
}

/// The index of one app's routes.
struct Indexed {
    app: Py<PyAny>,
    items: Vec<Py<PyAny>>,
    /// A copy of `app.routes` as it was indexed. `list ==` compares element identity first, in C,
    /// so an unchanged list costs a fraction of a microsecond at any size.
    snapshot: Py<PyList>,
    /// `isinstance(route, starlette.routing.Route)`, per item.
    is_route: Vec<bool>,
    /// How each route can be matched without calling its `matches`.
    native: Vec<Native>,
    /// The path of a [`Native`] route without parameters: its `path_regex` is `^<path>$`, which
    /// matches that path (and that path followed by a line feed, like any `$`), nothing else.
    literal: Vec<Option<Box<str>>>,
    index: RouteIndex,
}

/// Routes whose `matches` is a regex match on the path followed by a method check, with
/// parameter convertors that cannot fail on a text the regex accepted: they are matched here,
/// which saves a Python frame per candidate. Any other route is asked through `matches`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Native {
    /// `Route`, `APIRoute`: `scope["type"] == "http"`, `methods` checked.
    Http,
    /// `WebSocketRoute`, `APIWebSocketRoute`: `scope["type"] == "websocket"`.
    WebSocket,
    No,
}

enum State {
    Empty,
    Indexed(Box<Indexed>),
    /// The app's routes cannot be indexed: ask the stock function.
    Stock {
        app: Py<PyAny>,
    },
}

pub(super) struct RouteFinder {
    flavor: Flavor,
    /// `starlette.routing.Route`, base of the classes whose `matches` is called unbound.
    route_cls: Py<PyAny>,
    /// The route classes whose `matches` only depends on `path_regex`.
    known: Vec<Py<PyAny>>,
    http_classes: Vec<Py<PyAny>>,
    websocket_classes: Vec<Py<PyAny>>,
    /// The convertors of Starlette, whose `convert` cannot fail on a regex-checked text.
    convertors: Vec<Py<PyAny>>,
    /// The stock `_get_route_details`.
    stock: Py<PyAny>,
    /// `starlette.routing.Match.PARTIAL` and `.FULL`.
    partial: Py<PyAny>,
    full: Py<PyAny>,
    /// `Starlette.routes`, the property that is `self.router.routes`.
    routes_property: Py<PyAny>,
    /// The last app class found to use that property, whose routes are then read without it.
    plain_app_class: Mutex<Option<Py<PyAny>>>,
    /// The current state. The lock only guards the pointer swap: every Python call (route
    /// matching, comparing the route list, dropping Python objects) happens outside it, because
    /// Python may switch to another thread, which would block on the lock holding the GIL.
    state: Mutex<Arc<State>>,
}

impl RouteFinder {
    pub(super) fn new(
        py: Python<'_>,
        flavor: Flavor,
        route_cls: Py<PyAny>,
        known: Vec<Py<PyAny>>,
        stock: Py<PyAny>,
    ) -> PyResult<Self> {
        let routing = py.import("starlette.routing")?;
        let matches = routing.getattr("Match")?;
        let convertors = py.import("starlette.convertors")?;
        let classes = |module: &Bound<'_, PyModule>, names: &[&str]| -> PyResult<Vec<Py<PyAny>>> {
            names
                .iter()
                .map(|name| Ok(module.getattr(*name)?.unbind()))
                .collect()
        };
        let mut http_classes = classes(&routing, &["Route"])?;
        let mut websocket_classes = classes(&routing, &["WebSocketRoute"])?;
        if let Ok(fastapi) = py.import("fastapi.routing") {
            http_classes.extend(classes(&fastapi, &["APIRoute"])?);
            if let Ok(class) = fastapi.getattr("APIWebSocketRoute") {
                websocket_classes.push(class.unbind());
            }
        }
        Ok(RouteFinder {
            flavor,
            route_cls,
            known,
            http_classes,
            websocket_classes,
            convertors: classes(
                &convertors,
                &[
                    "StringConvertor",
                    "PathConvertor",
                    "IntegerConvertor",
                    "FloatConvertor",
                    "UUIDConvertor",
                ],
            )?,
            stock,
            partial: matches.getattr("PARTIAL")?.unbind(),
            full: matches.getattr("FULL")?.unbind(),
            routes_property: py
                .import("starlette.applications")?
                .getattr("Starlette")?
                .getattr("routes")?
                .unbind(),
            plain_app_class: Mutex::new(None),
            state: Mutex::new(Arc::new(State::Empty)),
        })
    }

    pub(super) fn flavor(&self) -> Flavor {
        self.flavor
    }

    /// The stock `_get_route_details(scope)`.
    pub(super) fn stock_route(&self, scope: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
        self.stock.bind(scope.py()).call1((scope,))?.extract()
    }

    /// The `route` of the stock function for `scope`: the path of the first top-level route
    /// that fully matches, else of the last one that partially matches.
    pub(super) fn route(&self, scope: &Bound<'_, PyDict>) -> PyResult<Option<String>> {
        let py = scope.py();
        let app = scope
            .get_item(intern!(py, "app"))?
            .ok_or_else(|| pyo3::exceptions::PyKeyError::new_err("app"))?;
        let routes = self.app_routes(py, &app)?;
        let mut state = Arc::clone(&self.state.lock_recover());
        if !self.is_current(py, &state, &app, &routes)? {
            let built = Arc::new(self.build(py, &app, &routes)?);
            // racing threads each build one; the last wins, all are equivalent
            let replaced = std::mem::replace(&mut *self.state.lock_recover(), Arc::clone(&built));
            drop(replaced);
            state = built;
        }
        match &*state {
            State::Stock { .. } => self.stock.bind(py).call1((scope,))?.extract(),
            State::Indexed(indexed) => self.scan(py, indexed, scope),
            State::Empty => Ok(None),
        }
    }

    /// `app.routes`; for an app whose class keeps the `Starlette.routes` property, that is
    /// `app.router.routes` without the call of the property.
    fn app_routes<'py>(
        &self,
        py: Python<'py>,
        app: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let class = app.get_type();
        let known = self
            .plain_app_class
            .lock_recover()
            .as_ref()
            .map(|known| known.clone_ref(py));
        let plain = match known {
            Some(known) if known.bind(py).is(&class) => true,
            _ => {
                let plain = class
                    .getattr(intern!(py, "routes"))
                    .is_ok_and(|property| property.is(self.routes_property.bind(py)));
                if plain {
                    let replaced = self
                        .plain_app_class
                        .lock_recover()
                        .replace(class.clone().into_any().unbind());
                    drop(replaced);
                }
                plain
            }
        };
        if plain {
            if let Ok(router) = app.getattr(intern!(py, "router")) {
                return router.getattr(intern!(py, "routes"));
            }
        }
        app.getattr(intern!(py, "routes"))
    }

    fn is_current(
        &self,
        py: Python<'_>,
        state: &State,
        app: &Bound<'_, PyAny>,
        routes: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        Ok(match state {
            State::Empty => false,
            State::Stock { app: known } => known.bind(py).is(app),
            State::Indexed(indexed) => {
                if !indexed.app.bind(py).is(app) {
                    return Ok(false);
                }
                routes.cast::<PyList>()?.eq(indexed.snapshot.bind(py))?
            }
        })
    }

    fn build(
        &self,
        py: Python<'_>,
        app: &Bound<'_, PyAny>,
        routes: &Bound<'_, PyAny>,
    ) -> PyResult<State> {
        let Ok(list) = routes.cast::<PyList>() else {
            return Ok(State::Stock {
                app: app.clone().unbind(),
            });
        };
        let mut items = Vec::with_capacity(list.len());
        let mut items_for_snapshot = Vec::with_capacity(list.len());
        let mut is_route = Vec::with_capacity(list.len());
        let mut native = Vec::with_capacity(list.len());
        let mut literal = Vec::with_capacity(list.len());
        let mut formats: Vec<Option<String>> = Vec::with_capacity(list.len());
        for route in list.iter() {
            if route.hasattr(intern!(py, "effective_route_contexts"))? {
                return Ok(State::Stock {
                    app: app.clone().unbind(),
                });
            }
            let known = self.known.iter().any(|k| route.get_type().is(k.bind(py)));
            formats.push(if known {
                route
                    .getattr(intern!(py, "path_format"))?
                    .extract::<String>()
                    .ok()
            } else {
                None
            });
            is_route.push(route.is_instance(self.route_cls.bind(py))?);
            let kind = self.native_kind(py, &route)?;
            literal.push(match (&kind, formats.last()) {
                (Native::No, _) | (_, None | Some(None)) => None,
                (_, Some(Some(format))) => self.literal_path(py, &route, format)?,
            });
            native.push(kind);
            items_for_snapshot.push(route.clone());
            items.push(route.unbind());
        }
        let prefixes: Vec<Prefix<'_>> = formats
            .iter()
            .map(|f| Prefix::from_path_format(f.as_deref()))
            .collect();
        Ok(State::Indexed(Box::new(Indexed {
            app: app.clone().unbind(),
            items,
            snapshot: PyList::new(py, &items_for_snapshot)?.unbind(),
            is_route,
            native,
            literal,
            index: RouteIndex::new(&prefixes),
        })))
    }

    /// `format` when the route has no parameter and its `path_regex` is exactly `^<format>$`.
    fn literal_path(
        &self,
        py: Python<'_>,
        route: &Bound<'_, PyAny>,
        format: &str,
    ) -> PyResult<Option<Box<str>>> {
        if format.contains(['{', '}']) {
            return Ok(None);
        }
        let escaped: String = api(py)?
            .re(py)
            .call_method1(intern!(py, "escape"), (format,))?
            .extract()?;
        let pattern: String = route
            .getattr(intern!(py, "path_regex"))?
            .getattr(intern!(py, "pattern"))?
            .extract()?;
        Ok((pattern == format!("^{escaped}$")).then(|| format.into()))
    }

    fn native_kind(&self, py: Python<'_>, route: &Bound<'_, PyAny>) -> PyResult<Native> {
        let ty = route.get_type();
        let is_in = |classes: &[Py<PyAny>]| classes.iter().any(|c| ty.is(c.bind(py)));
        let kind = if is_in(&self.http_classes) {
            Native::Http
        } else if is_in(&self.websocket_classes) {
            Native::WebSocket
        } else {
            return Ok(Native::No);
        };
        let params = route.getattr(intern!(py, "param_convertors"))?;
        for convertor in params.call_method0(intern!(py, "values"))?.try_iter()? {
            let ty = convertor?.get_type();
            if !self.convertors.iter().any(|c| ty.is(c.bind(py))) {
                return Ok(Native::No);
            }
        }
        Ok(kind)
    }

    /// `route.matches(scope)` for a [`Native`] route: `Some(true)` for a full match,
    /// `Some(false)` for a partial one, `None` for none.
    fn match_native(
        py: Python<'_>,
        route: &Bound<'_, PyAny>,
        native: (Native, Option<&str>),
        target: &Target<'_, '_>,
    ) -> PyResult<Option<bool>> {
        let (kind, literal) = native;
        let Target {
            scope,
            scope_type,
            path,
            path_text,
        } = *target;
        let expected = if kind == Native::Http {
            "http"
        } else {
            "websocket"
        };
        let type_matches = match scope_type.cast_exact::<PyString>() {
            Ok(text) => text.to_cow().is_ok_and(|text| text == expected),
            Err(_) => scope_type.eq(expected)?,
        };
        if !type_matches {
            return Ok(None);
        }
        let matched = match (literal, path_text) {
            (Some(literal), Some(path)) => {
                path == literal
                    || path
                        .strip_suffix('\n')
                        .is_some_and(|without_newline| without_newline == literal)
            }
            _ => !route
                .getattr(intern!(py, "path_regex"))?
                .call_method1(intern!(py, "match"), (path,))?
                .is_none(),
        };
        if !matched {
            return Ok(None);
        }
        if kind == Native::Http {
            let methods = route.getattr(intern!(py, "methods"))?;
            if methods.is_truthy()? {
                let method = scope
                    .get_item(intern!(py, "method"))?
                    .ok_or_else(|| pyo3::exceptions::PyKeyError::new_err("method"))?;
                return Ok(Some(methods.contains(method)?));
            }
        }
        Ok(Some(true))
    }

    fn scan(
        &self,
        py: Python<'_>,
        indexed: &Indexed,
        scope: &Bound<'_, PyDict>,
    ) -> PyResult<Option<String>> {
        let root_path_set = match scope.get_item(intern!(py, "root_path"))? {
            Some(root) => root.is_truthy()?,
            None => false,
        };
        let mut candidates = Vec::new();
        let path_object = scope.get_item(intern!(py, "path"))?;
        let path = path_object
            .as_ref()
            .and_then(|p| p.cast::<PyString>().ok())
            .and_then(|p| p.to_cow().ok());
        match (&path, root_path_set) {
            (Some(path), false) => indexed.index.candidates(path, &mut candidates),
            // the route path differs from `scope["path"]`: every route is a candidate
            _ => candidates.extend(0..indexed.items.len()),
        }
        let mut found = None;
        let scope_type = scope.get_item(intern!(py, "type"))?;
        for i in candidates {
            let route = indexed.items[i].bind(py);
            let (full, partial) =
                match (indexed.native[i], &scope_type, &path_object, root_path_set) {
                    (kind @ (Native::Http | Native::WebSocket), Some(ty), Some(p), false) => {
                        let target = Target {
                            scope,
                            scope_type: ty,
                            path: p,
                            path_text: path.as_deref(),
                        };
                        let native = (kind, indexed.literal[i].as_deref());
                        match Self::match_native(py, route, native, &target)? {
                            Some(full) => (full, !full),
                            None => (false, false),
                        }
                    }
                    _ => self.match_python(py, indexed, i, scope)?,
                };
            if full {
                return match route.getattr(intern!(py, "path")) {
                    Ok(path) => Ok(Some(path.extract()?)),
                    Err(err) if err.is_instance_of::<PyAttributeError>(py) => scope
                        .get_item(intern!(py, "path"))?
                        .map(|p| p.extract())
                        .transpose(),
                    Err(err) => Err(err),
                };
            }
            if partial {
                found = Some(route.getattr(intern!(py, "path"))?.extract()?);
            }
        }
        Ok(found)
    }

    /// `(full, partial)` of `matches` called on route `i`, the way the stock function calls it.
    fn match_python(
        &self,
        py: Python<'_>,
        indexed: &Indexed,
        i: usize,
        scope: &Bound<'_, PyDict>,
    ) -> PyResult<(bool, bool)> {
        {
            let route = indexed.items[i].bind(py);
            let outcome = if self.flavor == Flavor::FastApi && indexed.is_route[i] {
                self.route_cls
                    .bind(py)
                    .call_method1(intern!(py, "matches"), (route, scope))?
            } else {
                route.call_method1(intern!(py, "matches"), (scope,))?
            };
            let matched = outcome.get_item(0)?;
            Ok((
                matched.is(self.full.bind(py)),
                matched.is(self.partial.bind(py)),
            ))
        }
    }
}
