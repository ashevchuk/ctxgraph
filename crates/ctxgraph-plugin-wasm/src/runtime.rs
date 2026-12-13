//! The wasmtime engine, compiled components and per-call stores.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use ctxgraph_core::{Error, Result};
use wasmtime::component::{Component, Linker, ResourceTable};
use wasmtime::{Cache, CacheConfig, Config, Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

use crate::grants::Grants;

/// What a store holds during one call.
pub(crate) struct State {
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
    /// The plugin's options as JSON, returned by the `host.options` import.
    pub(crate) options: Arc<str>,
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

/// A component's identity on disk; a changed file is compiled again.
type ComponentKey = (PathBuf, u64, Option<SystemTime>);

/// One engine per compile cache directory, shared by every plugin loaded in
/// this process.
pub(crate) struct Runtime {
    pub(crate) engine: Engine,
    components: Mutex<HashMap<ComponentKey, Component>>,
}

impl Runtime {
    /// The runtime for `cache_dir`, created on first use.
    pub(crate) fn shared(cache_dir: &Path) -> Result<Arc<Self>> {
        static RUNTIMES: OnceLock<Mutex<HashMap<PathBuf, Arc<Runtime>>>> = OnceLock::new();
        let mut runtimes = RUNTIMES
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(runtime) = runtimes.get(cache_dir) {
            return Ok(runtime.clone());
        }
        let runtime = Arc::new(Self::new(cache_dir)?);
        runtimes.insert(cache_dir.to_path_buf(), runtime.clone());
        Ok(runtime)
    }

    fn new(cache_dir: &Path) -> Result<Self> {
        let failed = |what: &str, err: wasmtime::Error| {
            Error::Other(format!("cannot set up the WASM {what}: {err}").into())
        };
        let mut cache = CacheConfig::new();
        cache.with_directory(cache_dir);
        let mut config = Config::new();
        config.consume_fuel(true);
        config.cache(Some(
            Cache::new(cache).map_err(|e| failed("compile cache", e))?,
        ));
        let engine = Engine::new(&config).map_err(|e| failed("engine", e))?;
        Ok(Self {
            engine,
            components: Mutex::default(),
        })
    }

    /// The compiled component at `path`, compiled (or read from the compile
    /// cache) once per process and file version.
    pub(crate) fn component(&self, plugin: &str, path: &Path) -> Result<Component> {
        let failed = |message: String| Error::Plugin {
            name: plugin.to_owned(),
            message,
        };
        let metadata =
            std::fs::metadata(path).map_err(|err| failed(format!("{}: {err}", path.display())))?;
        let key = (path.to_path_buf(), metadata.len(), metadata.modified().ok());
        let mut components = self
            .components
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(component) = components.get(&key) {
            return Ok(component.clone());
        }
        let component = Component::from_file(&self.engine, path)
            .map_err(|err| failed(format!("cannot compile {}: {err:#}", path.display())))?;
        components.insert(key, component.clone());
        Ok(component)
    }

    /// A linker with WASI; the world's own imports are added by the caller.
    pub(crate) fn linker(&self, plugin: &str) -> Result<Linker<State>> {
        let mut linker = Linker::new(&self.engine);
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker).map_err(|err| Error::Plugin {
            name: plugin.to_owned(),
            message: format!("cannot link WASI: {err}"),
        })?;
        Ok(linker)
    }
}

/// Everything one call into a plugin needs besides the component.
#[derive(Debug, Clone)]
pub(crate) struct CallContext {
    pub(crate) plugin: String,
    pub(crate) grants: Grants,
    pub(crate) options: Arc<str>,
    pub(crate) fuel: u64,
    pub(crate) max_memory_bytes: usize,
}

impl CallContext {
    /// A fresh store for one call: nothing survives from earlier calls.
    pub(crate) fn store(&self, engine: &Engine) -> Result<Store<State>> {
        let state = State {
            wasi: self.grants.wasi_context(&self.plugin)?,
            table: ResourceTable::new(),
            limits: StoreLimitsBuilder::new()
                .memory_size(self.max_memory_bytes)
                .build(),
            options: self.options.clone(),
        };
        let mut store = Store::new(engine, state);
        store.limiter(|state| &mut state.limits);
        store
            .set_fuel(self.fuel)
            .map_err(|err| self.error("cannot set fuel", &err))?;
        Ok(store)
    }

    pub(crate) fn error(&self, what: &str, err: &wasmtime::Error) -> Error {
        Error::Plugin {
            name: self.plugin.clone(),
            message: format!("{what}: {err:#}"),
        }
    }
}
