// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! `default_span_details`: the span name and the extra attributes (`http.route`) of a request.

use super::routes::{Flavor, RouteFinder};
use crate::convert::value::attrs_from;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple};
use rustotel_core::Value;
use rustotel_http::{asgi_default_name, fastapi_route_name, starlette_route_name, RouteName};

/// `http.route` of the FastAPI and Starlette instrumentations.
const HTTP_ROUTE: &str = "http.route";

/// The route lookup of the FastAPI or the Starlette instrumentation, shared by the middleware
/// of one app and by the module-level `_get_route_details` / `_get_default_span_details`.
#[pyclass(name = "RouteDetails", module = "rustotel._native", frozen)]
pub struct RouteDetails {
    finder: RouteFinder,
    /// The stock `_get_default_span_details`, for scopes the native lookup does not model.
    stock_details: Py<PyAny>,
}

#[pymethods]
impl RouteDetails {
    /// `flavor` is `"fastapi"` or `"starlette"`; `known` the route classes whose matching only
    /// depends on their `path_format`; `stock` the stock `_get_route_details` and `stock_details` the stock
    /// `_get_default_span_details`, which serve every scope that is not exactly a `dict` (a `UserDict`, a
    /// subclass with its own lookups): the stock code defines their behaviour.
    #[new]
    fn new(
        py: Python<'_>,
        flavor: &str,
        route_cls: Py<PyAny>,
        known: Vec<Py<PyAny>>,
        stock: Py<PyAny>,
        stock_details: Py<PyAny>,
    ) -> PyResult<Self> {
        let flavor = match flavor {
            "fastapi" => Flavor::FastApi,
            "starlette" => Flavor::Starlette,
            other => {
                return Err(pyo3::exceptions::PyValueError::new_err(format!(
                    "unknown route flavor {other:?}"
                )))
            }
        };
        Ok(RouteDetails {
            finder: RouteFinder::new(py, flavor, route_cls, known, stock)?,
            stock_details,
        })
    }

    /// `_get_route_details(scope)`.
    fn route(&self, scope: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
        match scope.cast_exact::<PyDict>() {
            Ok(scope) => self.finder.route(scope),
            Err(_) => self.finder.stock_route(scope),
        }
    }

    /// A route lookup is the `default_span_details` callable of its instrumentation.
    fn __call__<'py>(&self, scope: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        self.span_details(scope)
    }

    /// `_get_default_span_details(scope)`: `(name, attributes)`.
    fn span_details<'py>(&self, scope: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        let py = scope.py();
        let Ok(scope) = scope.cast_exact::<PyDict>() else {
            return self.stock_details.bind(py).call1((scope,));
        };
        let method = scope
            .get_item("method")?
            .and_then(|m| m.extract::<String>().ok());
        let named = self.name(scope, method.as_deref(), super::capture_all_methods())?;
        let attributes = PyDict::new(py);
        if let Some(route) = &named.route {
            attributes.set_item(HTTP_ROUTE, route)?;
        }
        Ok(PyTuple::new(
            py,
            [
                named.name.into_pyobject(py)?.into_any(),
                attributes.into_any(),
            ],
        )?
        .into_any())
    }
}

impl RouteDetails {
    pub(super) fn name(
        &self,
        scope: &Bound<'_, PyDict>,
        method: Option<&str>,
        capture_all_methods: bool,
    ) -> PyResult<RouteName> {
        let route = self.finder.route(scope)?;
        Ok(match self.finder.flavor() {
            Flavor::FastApi => fastapi_route_name(method, route.as_deref(), capture_all_methods),
            Flavor::Starlette => starlette_route_name(method, route.as_deref()),
        })
    }
}

/// Where a middleware gets its span names from.
pub(super) enum Details {
    /// `get_default_span_details` of the ASGI instrumentation.
    Asgi,
    Routes(Py<RouteDetails>),
    /// A user callable `scope -> (name, attributes)`.
    Custom(Py<PyAny>),
}

pub(super) struct Resolved {
    pub name: String,
    pub extra: Vec<(String, Value)>,
}

impl Details {
    pub(super) fn from_py(arg: Option<&Bound<'_, PyAny>>) -> Self {
        match arg.filter(|a| !a.is_none()) {
            None => Details::Asgi,
            Some(a) => match a.cast::<RouteDetails>() {
                Ok(routes) => Details::Routes(routes.clone().unbind()),
                Err(_) => Details::Custom(a.clone().unbind()),
            },
        }
    }

    pub(super) fn resolve(
        &self,
        py: Python<'_>,
        scope: &Bound<'_, PyDict>,
        path: Option<&str>,
        method: Option<&str>,
        capture_all_methods: bool,
    ) -> PyResult<Resolved> {
        match self {
            Details::Asgi => Ok(Resolved {
                name: asgi_default_name(path, method, capture_all_methods),
                extra: Vec::new(),
            }),
            Details::Routes(routes) => {
                let named = routes.get().name(scope, method, capture_all_methods)?;
                Ok(Resolved {
                    name: named.name,
                    extra: named
                        .route
                        .map(|r| (HTTP_ROUTE.to_owned(), Value::String(r)))
                        .into_iter()
                        .collect(),
                })
            }
            Details::Custom(callable) => {
                let result = callable.bind(py).call1((scope,))?;
                let (name, attributes): (String, Bound<'_, PyAny>) = result.extract()?;
                Ok(Resolved {
                    name,
                    extra: attrs_from(Some(&attributes))?,
                })
            }
        }
    }
}

/// `attributes.update(additional)`: an existing key keeps its position.
pub(super) fn merge(attributes: &mut Vec<(String, Value)>, extra: Vec<(String, Value)>) {
    for (key, value) in extra {
        match attributes.iter_mut().find(|(known, _)| *known == key) {
            Some(slot) => slot.1 = value,
            None => attributes.push((key, value)),
        }
    }
}
