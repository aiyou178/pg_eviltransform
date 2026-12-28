pub use eviltransform::{coord, ewkb};
pub use jenksbins as jenks;
pub mod gserialized;

#[cfg(all(test, feature = "extension"))]
pub mod pg_test {
    pub fn setup(_options: Vec<&str>) {}

    pub fn postgresql_conf_options() -> Vec<&'static str> {
        vec![]
    }
}

#[cfg(feature = "extension")]
pgrx::pg_module_magic!();

#[cfg(feature = "extension")]
#[pgrx::pg_schema]
mod eviltransform_internal {}

#[cfg(feature = "extension")]
mod extension {
    use std::cell::Cell;
    use std::ffi::{CStr, CString};
    use std::ptr;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};

    use pgrx::Internal;
    use pgrx::direct_function_call;
    use pgrx::prelude::*;

    use crate::coord::TransformKind;
    use crate::gserialized::{self, TransformOutcome};
    use crate::jenks::{self, JenksCollector, JenksCounts};

    const SRID_WGS84: i32 = 4326;
    const SRID_GCJ02: i32 = 990001;
    const SRID_BD09: i32 = 990002;
    const MAX_ALLOC_SIZE: usize = 0x3fff_ffff;
    const MCXT_ALLOC_NO_OOM: i32 = pg_sys::MCXT_ALLOC_NO_OOM as i32;

    #[repr(C, align(8))]
    struct StackPointBuffer([u8; 48]);

    #[inline(always)]
    fn direct_custom_kind(src_srid: i32, dst_srid: i32) -> Option<TransformKind> {
        match (src_srid, dst_srid) {
            (SRID_WGS84, SRID_GCJ02) => Some(TransformKind::Wgs2Gcj),
            (SRID_GCJ02, SRID_WGS84) => Some(TransformKind::Gcj2Wgs),
            (SRID_WGS84, SRID_BD09) => Some(TransformKind::Wgs2Bd),
            (SRID_BD09, SRID_WGS84) => Some(TransformKind::Bd2Wgs),
            (SRID_GCJ02, SRID_BD09) => Some(TransformKind::Gcj2Bd),
            (SRID_BD09, SRID_GCJ02) => Some(TransformKind::Bd2Gcj),
            _ => None,
        }
    }

    #[inline(always)]
    unsafe fn datum_to_f64(datum: pg_sys::Datum) -> f64 {
        if std::mem::size_of::<i64>() <= std::mem::size_of::<pg_sys::Datum>() {
            f64::from_bits(datum.value() as u64)
        } else {
            unsafe { *datum.cast_mut_ptr::<f64>() }
        }
    }

    /// Panic-free, allocation-checked fast path for uncompressed non-boxed Cartesian
    /// POINT geometries on identity or direct custom transforms. Returns `None` for
    /// any case needing PostGIS delegation, TOAST detoasting, general geometry
    /// traversal, SRID relabeling, or OOM error reporting.
    #[inline(always)]
    unsafe fn try_fast_point_transform(
        geom_datum: pg_sys::Datum,
        src_srid_override: Option<i32>,
        dst_srid: i32,
    ) -> Option<pg_sys::Datum> {
        let geom_ptr = geom_datum.cast_mut_ptr::<pg_sys::varlena>();
        let (_, payload) = unsafe { uncompressed_varlena_payload(geom_ptr) }?;
        if payload.len() < 4 {
            return None;
        }
        let actual_srid = gserialized::read_srid_3bytes(payload[0], payload[1], payload[2]);
        let src_srid = src_srid_override.unwrap_or(actual_srid);
        if src_srid == dst_srid {
            if actual_srid == gserialized::clamp_srid(dst_srid) {
                return Some(geom_datum);
            }
            return None;
        }
        let kind = direct_custom_kind(src_srid, dst_srid)?;
        let (flags, npoints, ndims) = gserialized::inspect_fast_point_payload(payload)?;
        let total_len = payload.len() + 4;
        let dst = unsafe { raw_palloc_extended(total_len, MCXT_ALLOC_NO_OOM) }.cast::<u8>();
        if dst.is_null() {
            return None;
        }
        unsafe { set_varsize_4b(dst, total_len) };
        let dst_payload = unsafe { std::slice::from_raw_parts_mut(dst.add(4), payload.len()) };
        gserialized::transform_fast_point_payload_into(
            payload,
            dst_payload,
            flags,
            npoints,
            ndims,
            kind,
            dst_srid,
        );
        Some(pg_sys::Datum::from(dst.cast::<pg_sys::varlena>()))
    }

    const MODE_WGS2GCJ: i32 = 1;
    const MODE_GCJ2WGS: i32 = 2;
    const MODE_WGS2BD: i32 = 3;
    const MODE_BD2WGS: i32 = 4;
    const MODE_GCJ2BD: i32 = 5;
    const MODE_BD2GCJ: i32 = 6;

    #[inline]
    fn transform_bytes(mut input: Vec<u8>, kind: TransformKind) -> Vec<u8> {
        if let Err(err) = crate::ewkb::transform_ewkb_in_place(&mut input, kind) {
            error!("failed to transform EWKB geometry: {err}");
        }
        input
    }

    #[inline]
    fn kind_from_mode(mode: i32) -> TransformKind {
        match mode {
            MODE_WGS2GCJ => TransformKind::Wgs2Gcj,
            MODE_GCJ2WGS => TransformKind::Gcj2Wgs,
            MODE_WGS2BD => TransformKind::Wgs2Bd,
            MODE_BD2WGS => TransformKind::Bd2Wgs,
            MODE_GCJ2BD => TransformKind::Gcj2Bd,
            MODE_BD2GCJ => TransformKind::Bd2Gcj,
            _ => error!("unsupported transform mode: {mode}"),
        }
    }

    #[pg_extern(
        immutable,
        strict,
        parallel_safe,
        name = "__st_eviltransform_ewkb",
        schema = "eviltransform_internal"
    )]
    fn st_eviltransform_ewkb_internal(input: Vec<u8>, mode: i32) -> Vec<u8> {
        transform_bytes(input, kind_from_mode(mode))
    }

    unsafe extern "C" {
        #[link_name = "palloc_extended"]
        fn raw_palloc_extended(size: usize, flags: i32) -> *mut std::ffi::c_void;
        #[link_name = "pfree"]
        fn raw_pfree(pointer: *mut std::ffi::c_void);
    }

    /// Inspects an uncompressed PostgreSQL varlena (4-byte or 1-byte short header)
    /// without calling `pg_detoast_datum`, returning `(header_len, payload)`.
    /// Returns `None` for compressed or external TOAST datums.
    #[inline(always)]
    unsafe fn uncompressed_varlena_payload<'a>(
        ptr: *const pg_sys::varlena,
    ) -> Option<(usize, &'a [u8])> {
        #[cfg(target_endian = "little")]
        unsafe {
            let base = ptr.cast::<u8>();
            let b0 = *base;
            if (b0 & 0x03) == 0 {
                let raw_hdr = ptr::read_unaligned(base.cast::<u32>());
                let total_len = (raw_hdr >> 2) as usize;
                if total_len < 4 {
                    return None;
                }
                Some((4, std::slice::from_raw_parts(base.add(4), total_len - 4)))
            } else if (b0 & 0x01) == 1 && b0 != 1 {
                let total_len = (b0 >> 1) as usize;
                if total_len < 1 {
                    return None;
                }
                Some((1, std::slice::from_raw_parts(base.add(1), total_len - 1)))
            } else {
                None
            }
        }
        #[cfg(not(target_endian = "little"))]
        unsafe {
            let base = ptr.cast::<u8>();
            let b0 = *base;
            if (b0 & 0xC0) == 0 {
                let raw_hdr = ptr::read_unaligned(base.cast::<u32>());
                let total_len = (raw_hdr & 0x3FFF_FFFF) as usize;
                if total_len < 4 {
                    return None;
                }
                Some((4, std::slice::from_raw_parts(base.add(4), total_len - 4)))
            } else if (b0 & 0x80) != 0 && b0 != 0x80 {
                let total_len = (b0 & 0x7F) as usize;
                if total_len < 1 {
                    return None;
                }
                Some((1, std::slice::from_raw_parts(base.add(1), total_len - 1)))
            } else {
                None
            }
        }
    }

    #[inline(always)]
    unsafe fn set_varsize_4b(ptr: *mut u8, total_len: usize) {
        debug_assert!(total_len <= MAX_ALLOC_SIZE);
        #[cfg(target_endian = "little")]
        unsafe {
            let hdr = (total_len as u32) << 2;
            ptr::write_unaligned(ptr.cast::<u32>(), hdr);
        }
        #[cfg(not(target_endian = "little"))]
        unsafe {
            pg_sys::SET_VARSIZE!(ptr.cast::<pg_sys::varlena>(), total_len as i32);
        }
    }

    #[inline(always)]
    fn palloc_geometry_buffer(total_len: usize) -> *mut u8 {
        if total_len < 4 || total_len > MAX_ALLOC_SIZE {
            error!("invalid geometry allocation size: {total_len}");
        }
        let ptr = unsafe { raw_palloc_extended(total_len, MCXT_ALLOC_NO_OOM) }.cast::<u8>();
        if ptr.is_null() {
            error!("out of memory allocating geometry buffer ({total_len} bytes)");
        }
        unsafe { set_varsize_4b(ptr, total_len) };
        ptr
    }

    #[derive(Clone, Copy)]
    struct PostgisFns {
        st_transform_geom_int: pg_sys::Oid,
        st_transform_geom_text: pg_sys::Oid,
        st_transform_geom_text_int: pg_sys::Oid,
        st_transform_geom_text_text: pg_sys::Oid,
        postgis_dropbbox: pg_sys::Oid,
        postgis_addbbox: pg_sys::Oid,
        geometry_oid: pg_sys::Oid,
    }

    #[derive(Clone, Copy)]
    struct CachedPostgisFns {
        database: pg_sys::Oid,
        generation: u64,
        fns: PostgisFns,
    }

    static CATALOG_GENERATION: AtomicU64 = AtomicU64::new(0);
    thread_local! {
        static POSTGIS_FNS: Cell<Option<CachedPostgisFns>> = const { Cell::new(None) };
    }

    unsafe extern "C-unwind" fn invalidate_postgis_fns(
        _arg: pg_sys::Datum,
        _cacheid: i32,
        _hashvalue: u32,
    ) {
        // Callbacks must not allocate, query catalogs, or borrow the cache.
        CATALOG_GENERATION.fetch_add(1, Ordering::Relaxed);
    }

    fn ensure_invalidation_callbacks() {
        static CALLBACKS: OnceLock<()> = OnceLock::new();
        CALLBACKS.get_or_init(|| unsafe {
            for cache in [
                pg_sys::SysCacheIdentifier::PROCOID,
                pg_sys::SysCacheIdentifier::TYPEOID,
                pg_sys::SysCacheIdentifier::NAMESPACEOID,
            ] {
                pg_sys::CacheRegisterSyscacheCallback(
                    cache as i32,
                    Some(invalidate_postgis_fns),
                    pg_sys::Datum::from(0usize),
                );
            }
        });
    }

    fn lookup_regprocedure_oid(sig: &str) -> pg_sys::Oid {
        let signature =
            CString::new(sig).unwrap_or_else(|_| error!("invalid regprocedure signature: {sig}"));
        unsafe {
            direct_function_call::<pg_sys::Oid>(
                pg_sys::regprocedurein,
                &[signature.as_c_str().into_datum()],
            )
            .unwrap_or_else(|| error!("regprocedure not found: {sig}"))
        }
    }

    fn extension_schema_oid(ext_oid: pg_sys::Oid) -> pg_sys::Oid {
        // Read pg_extension directly with AccessShareLock so lookups stay read-only
        // (safe inside parallel workers) and identical across PG15-19.
        unsafe {
            let lock = pg_sys::AccessShareLock as pg_sys::LOCKMODE;
            let rel = pg_sys::table_open(pg_sys::ExtensionRelationId, lock);
            let mut key = pg_sys::ScanKeyData::default();
            pg_sys::ScanKeyInit(
                &mut key,
                pg_sys::Anum_pg_extension_oid as pg_sys::AttrNumber,
                pg_sys::BTEqualStrategyNumber as pg_sys::StrategyNumber,
                pg_sys::Oid::from_u32(pg_sys::F_OIDEQ),
                pg_sys::Datum::from(ext_oid),
            );
            let scan = pg_sys::systable_beginscan(
                rel,
                pg_sys::Oid::from_u32(pg_sys::ExtensionOidIndexId),
                true,
                ptr::null_mut(),
                1,
                &mut key,
            );
            let tuple = pg_sys::systable_getnext(scan);
            let nsp_oid = if !tuple.is_null() {
                (*pg_sys::GETSTRUCT!(tuple)
                    .get()
                    .cast::<pg_sys::FormData_pg_extension>())
                .extnamespace
            } else {
                pg_sys::InvalidOid
            };
            pg_sys::systable_endscan(scan);
            pg_sys::table_close(rel, lock);
            nsp_oid
        }
    }

    fn postgis_schema_ident() -> String {
        unsafe {
            let ext_oid = pg_sys::get_extension_oid(c"postgis".as_ptr(), true);
            if ext_oid == pg_sys::InvalidOid {
                error!("PostGIS extension is not installed");
            }
            let nsp_oid = extension_schema_oid(ext_oid);
            if nsp_oid == pg_sys::InvalidOid {
                error!("PostGIS extension schema not found");
            }
            let nsp_name = pg_sys::get_namespace_name(nsp_oid);
            if nsp_name.is_null() {
                error!("PostGIS extension schema name not found");
            }
            let quoted = pg_sys::quote_identifier(nsp_name);
            let ident = CStr::from_ptr(quoted)
                .to_str()
                .unwrap_or_else(|err| error!("PostGIS schema name is not valid UTF-8: {err}"))
                .to_owned();
            if quoted != nsp_name.cast_const() {
                pg_sys::pfree(quoted as *mut std::ffi::c_void);
            }
            pg_sys::pfree(nsp_name.cast());
            ident
        }
    }

    fn postgis_fns() -> PostgisFns {
        ensure_invalidation_callbacks();
        let database = unsafe { pg_sys::MyDatabaseId };
        let generation = CATALOG_GENERATION.load(Ordering::Relaxed);
        if let Some(cached) = POSTGIS_FNS.with(Cell::get)
            && cached.database == database
            && cached.generation == generation
        {
            return cached.fns;
        }
        let fns = {
            // Resolve PostGIS objects in their owning schema, independent of search_path.
            let schema = postgis_schema_ident();
            let st_transform_geom_int = lookup_regprocedure_oid(&format!(
                "{schema}.st_transform({schema}.geometry,integer)"
            ));
            PostgisFns {
                st_transform_geom_int,
                st_transform_geom_text: lookup_regprocedure_oid(&format!(
                    "{schema}.st_transform({schema}.geometry,text)"
                )),
                st_transform_geom_text_int: lookup_regprocedure_oid(&format!(
                    "{schema}.st_transform({schema}.geometry,text,integer)"
                )),
                st_transform_geom_text_text: lookup_regprocedure_oid(&format!(
                    "{schema}.st_transform({schema}.geometry,text,text)"
                )),
                postgis_dropbbox: lookup_regprocedure_oid(&format!(
                    "{schema}.postgis_dropbbox({schema}.geometry)"
                )),
                postgis_addbbox: lookup_regprocedure_oid(&format!(
                    "{schema}.postgis_addbbox({schema}.geometry)"
                )),
                geometry_oid: unsafe { pg_sys::get_func_rettype(st_transform_geom_int) },
            }
        };
        POSTGIS_FNS.with(|cache| {
            cache.set(Some(CachedPostgisFns {
                database,
                generation,
                fns,
            }))
        });
        fns
    }

    #[derive(Clone, Copy)]
    enum PostgisFnSlot {
        TransformGeomInt = 0,
        TransformGeomText = 1,
        TransformGeomTextInt = 2,
        TransformGeomTextText = 3,
        DropBBox = 4,
        AddBBox = 5,
    }

    #[repr(C)]
    struct CallSiteCache {
        database: pg_sys::Oid,
        generation: u64,
        fns: PostgisFns,
        arg0_fn_expr: *const pg_sys::Node,
        arg0_validated: bool,
        slots: [pg_sys::FmgrInfo; 6],
    }

    #[repr(C)]
    struct LocalFcinfo3 {
        base: pg_sys::FunctionCallInfoBaseData,
        args: [pg_sys::NullableDatum; 3],
    }

    const _: () = {
        assert!(
            std::mem::offset_of!(LocalFcinfo3, args)
                == std::mem::offset_of!(pg_sys::FunctionCallInfoBaseData, args)
        );
    };

    struct CallSite {
        fns: PostgisFns,
        cache: *mut CallSiteCache,
        fn_mcxt: pg_sys::MemoryContext,
    }

    impl CallSite {
        #[inline(always)]
        fn from_fcinfo(fcinfo: pg_sys::FunctionCallInfo) -> Self {
            if !fcinfo.is_null() {
                let flinfo = unsafe { (*fcinfo).flinfo };
                if !flinfo.is_null() {
                    let cache = unsafe { (*flinfo).fn_extra.cast::<CallSiteCache>() };
                    if !cache.is_null() {
                        let database = unsafe { pg_sys::MyDatabaseId };
                        let generation = CATALOG_GENERATION.load(Ordering::Relaxed);
                        let (cached_db, cached_gen) =
                            unsafe { ((*cache).database, (*cache).generation) };
                        if cached_db == database && cached_gen == generation {
                            return Self {
                                fns: unsafe { (*cache).fns },
                                cache,
                                fn_mcxt: unsafe { (*flinfo).fn_mcxt },
                            };
                        }
                    }
                }
            }
            Self::init_or_refresh(fcinfo)
        }

        #[cold]
        #[inline(never)]
        fn init_or_refresh(fcinfo: pg_sys::FunctionCallInfo) -> Self {
            ensure_invalidation_callbacks();
            let database = unsafe { pg_sys::MyDatabaseId };
            let generation = CATALOG_GENERATION.load(Ordering::Relaxed);
            let fns = postgis_fns();

            if !fcinfo.is_null() {
                let flinfo = unsafe { (*fcinfo).flinfo };
                if !flinfo.is_null() {
                    let fn_mcxt = unsafe { (*flinfo).fn_mcxt };
                    if !fn_mcxt.is_null() {
                        let mut cache = unsafe { (*flinfo).fn_extra.cast::<CallSiteCache>() };
                        unsafe {
                            if cache.is_null() {
                                cache = pg_sys::MemoryContextAllocZero(
                                    fn_mcxt,
                                    std::mem::size_of::<CallSiteCache>(),
                                )
                                .cast::<CallSiteCache>();
                                (*flinfo).fn_extra = cache.cast();
                            } else {
                                (*cache).slots = [pg_sys::FmgrInfo::default(); 6];
                            }
                            (*cache).database = database;
                            (*cache).generation = generation;
                            (*cache).fns = fns;
                            (*cache).arg0_fn_expr = ptr::null();
                            (*cache).arg0_validated = false;
                        }
                        return Self {
                            fns,
                            cache,
                            fn_mcxt,
                        };
                    }
                }
            }

            Self {
                fns,
                cache: ptr::null_mut(),
                fn_mcxt: ptr::null_mut(),
            }
        }

        #[inline(always)]
        fn ensure_geometry_arg0(&self, fcinfo: pg_sys::FunctionCallInfo) {
            if !self.cache.is_null() && !fcinfo.is_null() {
                let flinfo = unsafe { (*fcinfo).flinfo };
                if !flinfo.is_null() {
                    let fn_expr = unsafe { (*flinfo).fn_expr };
                    if !fn_expr.is_null()
                        && unsafe {
                            (*self.cache).arg0_validated && (*self.cache).arg0_fn_expr == fn_expr
                        }
                    {
                        return;
                    }
                }
            }
            self.validate_geometry_arg0_slow(fcinfo);
        }

        #[cold]
        #[inline(never)]
        fn validate_geometry_arg0_slow(&self, fcinfo: pg_sys::FunctionCallInfo) {
            let flinfo = if fcinfo.is_null() {
                ptr::null_mut()
            } else {
                unsafe { (*fcinfo).flinfo }
            };
            let arg_oid = if flinfo.is_null() {
                pg_sys::InvalidOid
            } else {
                unsafe { pg_sys::get_fn_expr_argtype(flinfo, 0) }
            };
            if arg_oid == pg_sys::InvalidOid
                || (arg_oid != self.fns.geometry_oid
                    && unsafe { pg_sys::getBaseType(arg_oid) } != self.fns.geometry_oid)
            {
                error!("ST_EvilTransform requires a PostGIS geometry");
            }
            if !self.cache.is_null() && !flinfo.is_null() {
                let fn_expr = unsafe { (*flinfo).fn_expr };
                if !fn_expr.is_null() {
                    unsafe {
                        (*self.cache).arg0_fn_expr = fn_expr;
                        (*self.cache).arg0_validated = true;
                    }
                }
            }
        }

        #[inline]
        fn oid(&self, slot: PostgisFnSlot) -> pg_sys::Oid {
            match slot {
                PostgisFnSlot::TransformGeomInt => self.fns.st_transform_geom_int,
                PostgisFnSlot::TransformGeomText => self.fns.st_transform_geom_text,
                PostgisFnSlot::TransformGeomTextInt => self.fns.st_transform_geom_text_int,
                PostgisFnSlot::TransformGeomTextText => self.fns.st_transform_geom_text_text,
                PostgisFnSlot::DropBBox => self.fns.postgis_dropbbox,
                PostgisFnSlot::AddBBox => self.fns.postgis_addbbox,
            }
        }

        fn call_nullable(
            &self,
            slot: PostgisFnSlot,
            args: &[pg_sys::Datum],
        ) -> Option<pg_sys::Datum> {
            // Keep per-call-site FmgrInfo in fn_mcxt so PostGIS retains PROJSRSCache
            // and SQL function plans across rows, while still handling NULL returns.
            assert!(args.len() <= 3);
            let oid = self.oid(slot);
            unsafe {
                let mut stack_flinfo = pg_sys::FmgrInfo::default();
                let flinfo = if !self.cache.is_null() {
                    let cached = &raw mut (*self.cache).slots[slot as usize];
                    if (*cached).fn_oid != oid || (*cached).fn_addr.is_none() {
                        *cached = pg_sys::FmgrInfo::default();
                        pg_sys::fmgr_info_cxt(oid, cached, self.fn_mcxt);
                    }
                    cached
                } else {
                    pg_sys::fmgr_info(oid, &mut stack_flinfo);
                    &raw mut stack_flinfo
                };

                let mut local = LocalFcinfo3 {
                    base: pg_sys::FunctionCallInfoBaseData::default(),
                    args: [pg_sys::NullableDatum::default(); 3],
                };
                local.base.flinfo = flinfo;
                local.base.fncollation = pg_sys::InvalidOid;
                local.base.nargs = args.len() as i16;
                for (arg_slot, value) in local.args.iter_mut().zip(args) {
                    arg_slot.value = *value;
                    arg_slot.isnull = false;
                }

                let func = (*flinfo)
                    .fn_addr
                    .unwrap_or_else(|| error!("PostGIS function has no address"));
                let fcinfo = (&raw mut local).cast::<pg_sys::FunctionCallInfoBaseData>();
                let datum = pg_sys::ffi::pg_guard_ffi_boundary(|| func(fcinfo));
                if (*fcinfo).isnull { None } else { Some(datum) }
            }
        }
    }

    /// Tracks ownership of a geometry varlena `Datum` so intermediate results are
    /// freed once without ever freeing or mutating a caller-borrowed datum.
    struct OwnedDatum {
        datum: pg_sys::Datum,
        owned: bool,
    }

    impl OwnedDatum {
        #[inline]
        fn borrowed(datum: pg_sys::Datum) -> Self {
            Self {
                datum,
                owned: false,
            }
        }

        #[inline]
        fn owned(datum: pg_sys::Datum) -> Self {
            Self { datum, owned: true }
        }

        #[inline]
        fn into_raw(mut self) -> pg_sys::Datum {
            self.owned = false;
            self.datum
        }
    }

    impl Drop for OwnedDatum {
        #[inline(always)]
        fn drop(&mut self) {
            if self.owned {
                unsafe { raw_pfree(self.datum.cast_mut_ptr()) };
            }
        }
    }

    struct BorrowedText {
        datum: pg_sys::Datum,
        detoasted: *mut pg_sys::varlena,
        owns_detoasted: bool,
        data: *const u8,
        len: usize,
    }

    impl BorrowedText {
        #[inline(always)]
        fn from_datum(datum: pg_sys::Datum) -> Self {
            let ptr = datum.cast_mut_ptr::<pg_sys::varlena>();
            if let Some((_, payload)) = unsafe { uncompressed_varlena_payload(ptr) } {
                return Self {
                    datum,
                    detoasted: ptr::null_mut(),
                    owns_detoasted: false,
                    data: payload.as_ptr(),
                    len: payload.len(),
                };
            }
            Self::from_toasted(datum, ptr)
        }

        #[cold]
        #[inline(never)]
        fn from_toasted(datum: pg_sys::Datum, original: *mut pg_sys::varlena) -> Self {
            let detoasted = unsafe { pg_sys::pg_detoast_datum_packed(original) };
            let owns_detoasted = detoasted != original;
            let (_, payload) = unsafe { uncompressed_varlena_payload(detoasted) }
                .unwrap_or_else(|| error!("failed to inspect detoasted text datum"));
            Self {
                datum,
                detoasted,
                owns_detoasted,
                data: payload.as_ptr(),
                len: payload.len(),
            }
        }

        #[inline(always)]
        fn as_bytes(&self) -> &[u8] {
            unsafe { std::slice::from_raw_parts(self.data, self.len) }
        }
    }

    impl Drop for BorrowedText {
        #[inline(always)]
        fn drop(&mut self) {
            if self.owns_detoasted {
                unsafe { raw_pfree(self.detoasted.cast()) };
            }
        }
    }

    struct ReadyGeometry {
        input: pg_sys::Datum,
        ptr: *mut pg_sys::varlena,
        header_len: usize,
        payload_len: usize,
        owns_ptr: bool,
        input_owned: bool,
    }

    impl ReadyGeometry {
        #[inline(always)]
        fn from_owned(input: OwnedDatum) -> Self {
            let input_owned = input.owned;
            let raw = input.into_raw();
            let original = raw.cast_mut_ptr::<pg_sys::varlena>();
            if let Some((header_len, payload)) = unsafe { uncompressed_varlena_payload(original) } {
                return Self {
                    input: raw,
                    ptr: original,
                    header_len,
                    payload_len: payload.len(),
                    owns_ptr: input_owned,
                    input_owned,
                };
            }
            Self::from_toasted(raw, original, input_owned)
        }

        #[cold]
        #[inline(never)]
        fn from_toasted(
            raw: pg_sys::Datum,
            original: *mut pg_sys::varlena,
            input_owned: bool,
        ) -> Self {
            let ptr = unsafe { pg_sys::pg_detoast_datum(original) };
            let (header_len, payload) = unsafe { uncompressed_varlena_payload(ptr) }
                .unwrap_or_else(|| error!("detoasted geometry is not an uncompressed varlena"));
            if input_owned {
                if ptr != original {
                    unsafe { raw_pfree(original.cast()) };
                }
                Self {
                    input: pg_sys::Datum::from(ptr),
                    ptr,
                    header_len,
                    payload_len: payload.len(),
                    owns_ptr: true,
                    input_owned: true,
                }
            } else {
                Self {
                    input: raw,
                    ptr,
                    header_len,
                    payload_len: payload.len(),
                    owns_ptr: ptr != original,
                    input_owned: false,
                }
            }
        }

        #[inline(always)]
        fn payload(&self) -> &[u8] {
            unsafe {
                std::slice::from_raw_parts(
                    self.ptr.cast::<u8>().add(self.header_len),
                    self.payload_len,
                )
            }
        }

        #[inline(always)]
        fn srid(&self) -> i32 {
            match gserialized::read_srid_from_payload(self.payload()) {
                Ok(srid) => srid,
                Err(err) => error!("failed to read geometry SRID: {err}"),
            }
        }

        #[inline(always)]
        fn into_owned_4b_buffer(mut self) -> (*mut u8, usize) {
            let total_len = self.payload_len + 4;
            if self.owns_ptr && self.header_len == 4 {
                let ptr = self.ptr.cast::<u8>();
                self.owns_ptr = false;
                return (ptr, total_len);
            }
            let dst = palloc_geometry_buffer(total_len);
            unsafe {
                ptr::copy_nonoverlapping(
                    self.ptr.cast::<u8>().add(self.header_len),
                    dst.add(4),
                    self.payload_len,
                );
            }
            (dst, total_len)
        }

        fn relabel_srid(self, dst_srid: i32) -> OwnedDatum {
            let clamped = gserialized::clamp_srid(dst_srid);
            if self.srid() == clamped {
                return self.into_identity();
            }
            let (dst, total_len) = self.into_owned_4b_buffer();
            let owned = OwnedDatum::owned(pg_sys::Datum::from(dst.cast::<pg_sys::varlena>()));
            let buf = unsafe { std::slice::from_raw_parts_mut(dst, total_len) };
            if let Err(err) = gserialized::write_srid_in_gserialized(buf, clamped) {
                error!("failed to update geometry SRID: {err}");
            }
            owned
        }

        #[inline]
        fn into_identity(mut self) -> OwnedDatum {
            if self.input_owned {
                self.owns_ptr = false;
                OwnedDatum::owned(pg_sys::Datum::from(self.ptr))
            } else {
                OwnedDatum::borrowed(self.input)
            }
        }

        fn call_postgis_nullable(
            mut self,
            site: &CallSite,
            slot: PostgisFnSlot,
            extra_args: &[pg_sys::Datum],
        ) -> Option<OwnedDatum> {
            let arg = pg_sys::Datum::from(self.ptr);
            let mut args = [pg_sys::Datum::from(0usize); 3];
            args[0] = arg;
            for (idx, value) in extra_args.iter().enumerate() {
                args[idx + 1] = *value;
            }
            let out = site.call_nullable(slot, &args[..1 + extra_args.len()])?;
            if out == arg {
                let owned = self.owns_ptr;
                self.owns_ptr = false;
                Some(OwnedDatum { datum: out, owned })
            } else {
                Some(OwnedDatum::owned(out))
            }
        }

        #[inline]
        fn call_postgis_nonnull(
            self,
            site: &CallSite,
            slot: PostgisFnSlot,
            extra_args: &[pg_sys::Datum],
        ) -> OwnedDatum {
            self.call_postgis_nullable(site, slot, extra_args)
                .unwrap_or_else(|| error!("PostGIS function returned NULL"))
        }
    }

    impl Drop for ReadyGeometry {
        #[inline(always)]
        fn drop(&mut self) {
            if self.owns_ptr {
                unsafe { raw_pfree(self.ptr.cast()) };
            }
        }
    }

    fn call_postgis_nullable_consuming(
        mut input: OwnedDatum,
        site: &CallSite,
        slot: PostgisFnSlot,
        extra_args: &[pg_sys::Datum],
    ) -> Option<OwnedDatum> {
        let arg = input.datum;
        let mut args = [pg_sys::Datum::from(0usize); 3];
        args[0] = arg;
        for (idx, value) in extra_args.iter().enumerate() {
            args[idx + 1] = *value;
        }
        let out = site.call_nullable(slot, &args[..1 + extra_args.len()])?;
        if out == arg {
            let owned = input.owned;
            input.owned = false;
            Some(OwnedDatum { datum: out, owned })
        } else {
            Some(OwnedDatum::owned(out))
        }
    }

    #[inline]
    fn call_postgis_nonnull_consuming(
        input: OwnedDatum,
        site: &CallSite,
        slot: PostgisFnSlot,
        extra_args: &[pg_sys::Datum],
    ) -> OwnedDatum {
        call_postgis_nullable_consuming(input, site, slot, extra_args)
            .unwrap_or_else(|| error!("PostGIS function returned NULL"))
    }

    #[inline(always)]
    fn apply_custom_transform(
        mut geom: ReadyGeometry,
        kind: TransformKind,
        dst_srid: i32,
        site: &CallSite,
    ) -> OwnedDatum {
        let payload = geom.payload();
        if let Some((flags, npoints, ndims)) = gserialized::inspect_fast_point_payload(payload) {
            if geom.owns_ptr && geom.header_len == 4 {
                let ptr = geom.ptr.cast::<u8>();
                let payload_len = geom.payload_len;
                geom.owns_ptr = false;
                let payload_mut =
                    unsafe { std::slice::from_raw_parts_mut(ptr.add(4), payload_len) };
                gserialized::transform_fast_point_payload_in_place(
                    payload_mut,
                    npoints,
                    kind,
                    dst_srid,
                );
                return OwnedDatum::owned(pg_sys::Datum::from(ptr.cast::<pg_sys::varlena>()));
            }
            let total_len = payload.len() + 4;
            let dst = palloc_geometry_buffer(total_len);
            let dst_payload = unsafe { std::slice::from_raw_parts_mut(dst.add(4), payload.len()) };
            gserialized::transform_fast_point_payload_into(
                payload,
                dst_payload,
                flags,
                npoints,
                ndims,
                kind,
                dst_srid,
            );
            return OwnedDatum::owned(pg_sys::Datum::from(dst.cast::<pg_sys::varlena>()));
        }

        apply_custom_transform_general(geom, kind, dst_srid, site)
    }

    #[inline(never)]
    fn apply_custom_transform_general(
        geom: ReadyGeometry,
        kind: TransformKind,
        dst_srid: i32,
        site: &CallSite,
    ) -> OwnedDatum {
        let (dst, total_len) = geom.into_owned_4b_buffer();
        let owned = OwnedDatum::owned(pg_sys::Datum::from(dst.cast::<pg_sys::varlena>()));
        let buf = unsafe { std::slice::from_raw_parts_mut(dst, total_len) };
        let outcome = match gserialized::transform_gserialized_in_place(buf, kind, dst_srid) {
            Ok(outcome) => outcome,
            Err(err) => error!("failed to transform PostGIS geometry: {err}"),
        };
        match outcome {
            TransformOutcome::Done => owned,
            TransformOutcome::RefreshBBoxViaPostgis => {
                let dropped =
                    call_postgis_nonnull_consuming(owned, site, PostgisFnSlot::DropBBox, &[]);
                call_postgis_nonnull_consuming(dropped, site, PostgisFnSlot::AddBBox, &[])
            }
        }
    }

    fn apply_custom_to_wgs_then_postgis(
        geometry: ReadyGeometry,
        kind: TransformKind,
        site: &CallSite,
        slot: PostgisFnSlot,
        extra_args: &[pg_sys::Datum],
    ) -> Option<OwnedDatum> {
        let payload = geometry.payload();
        if let Some((flags, npoints, ndims)) = gserialized::inspect_fast_point_payload(payload) {
            let total_len = payload.len() + 4;
            let mut stack = StackPointBuffer([0u8; 48]);
            unsafe { set_varsize_4b(stack.0.as_mut_ptr(), total_len) };
            gserialized::transform_fast_point_payload_into(
                payload,
                &mut stack.0[4..total_len],
                flags,
                npoints,
                ndims,
                kind,
                SRID_WGS84,
            );
            drop(geometry);
            let arg = pg_sys::Datum::from(stack.0.as_mut_ptr().cast::<pg_sys::varlena>());
            let mut args = [pg_sys::Datum::from(0usize); 3];
            args[0] = arg;
            for (idx, value) in extra_args.iter().enumerate() {
                args[idx + 1] = *value;
            }
            let out = site.call_nullable(slot, &args[..1 + extra_args.len()])?;
            if out == arg {
                let dst = palloc_geometry_buffer(total_len);
                unsafe {
                    ptr::copy_nonoverlapping(stack.0.as_ptr().add(4), dst.add(4), total_len - 4);
                }
                return Some(OwnedDatum::owned(pg_sys::Datum::from(
                    dst.cast::<pg_sys::varlena>(),
                )));
            }
            return Some(OwnedDatum::owned(out));
        }
        let wgs = apply_custom_transform(geometry, kind, SRID_WGS84, site);
        call_postgis_nullable_consuming(wgs, site, slot, extra_args)
    }

    #[unsafe(no_mangle)]
    #[doc(hidden)]
    pub extern "C" fn pg_finfo_st_eviltransform_integer_wrapper()
    -> &'static pg_sys::Pg_finfo_record {
        pg_sys::__pgrx_function_info_v1()
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C-unwind" fn st_eviltransform_integer_wrapper(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        if !fcinfo.is_null() && unsafe { (*fcinfo).nargs } == 2 {
            let flinfo = unsafe { (*fcinfo).flinfo };
            if !flinfo.is_null() {
                let cache = unsafe { (*flinfo).fn_extra.cast::<CallSiteCache>() };
                let fn_expr = unsafe { (*flinfo).fn_expr };
                if !cache.is_null()
                    && !fn_expr.is_null()
                    && unsafe {
                        (*cache).database == pg_sys::MyDatabaseId
                            && (*cache).generation == CATALOG_GENERATION.load(Ordering::Relaxed)
                            && (*cache).arg0_validated
                            && (*cache).arg0_fn_expr == fn_expr
                    }
                {
                    let args = unsafe { (*fcinfo).args.as_slice(2) };
                    if !args[0].isnull && !args[1].isnull {
                        let dst_srid = args[1].value.value() as i32;
                        if let Some(out) =
                            unsafe { try_fast_point_transform(args[0].value, None, dst_srid) }
                        {
                            unsafe { (*fcinfo).isnull = false };
                            return out;
                        }
                    }
                }
            }
        }
        unsafe { st_eviltransform_integer_slow(fcinfo) }
    }

    #[cold]
    #[inline(never)]
    unsafe fn st_eviltransform_integer_slow(fcinfo: pg_sys::FunctionCallInfo) -> pg_sys::Datum {
        unsafe {
            pg_sys::submodules::panic::pgrx_extern_c_guard(|| {
                if fcinfo.is_null() || (*fcinfo).nargs < 2 {
                    error!("ST_EvilTransform requires 2 arguments");
                }
                let site = CallSite::from_fcinfo(fcinfo);
                site.ensure_geometry_arg0(fcinfo);
                let args = (*fcinfo).args.as_slice(2);
                if args[0].isnull {
                    error!("ST_EvilTransform geometry argument must not be NULL");
                }
                if args[1].isnull {
                    error!("ST_EvilTransform dst_srid argument must not be NULL");
                }
                let geom_datum = args[0].value;
                let dst_srid = args[1].value.value() as i32;
                let result =
                    transform_integer(OwnedDatum::borrowed(geom_datum), None, dst_srid, &site);
                (*fcinfo).isnull = false;
                result.into_raw()
            })
        }
    }

    #[inline(always)]
    fn transform_integer(
        input: OwnedDatum,
        src_srid_override: Option<i32>,
        dst_srid: i32,
        site: &CallSite,
    ) -> OwnedDatum {
        let geometry = ReadyGeometry::from_owned(input);
        let src_srid = match src_srid_override {
            Some(srid) => srid,
            None => geometry.srid(),
        };

        if src_srid == dst_srid {
            return match src_srid_override {
                Some(srid) => geometry.relabel_srid(srid),
                None => geometry.into_identity(),
            };
        }

        match (src_srid, dst_srid) {
            (SRID_WGS84, SRID_GCJ02) => {
                apply_custom_transform(geometry, TransformKind::Wgs2Gcj, SRID_GCJ02, site)
            }
            (SRID_GCJ02, SRID_WGS84) => {
                apply_custom_transform(geometry, TransformKind::Gcj2Wgs, SRID_WGS84, site)
            }
            (SRID_WGS84, SRID_BD09) => {
                apply_custom_transform(geometry, TransformKind::Wgs2Bd, SRID_BD09, site)
            }
            (SRID_BD09, SRID_WGS84) => {
                apply_custom_transform(geometry, TransformKind::Bd2Wgs, SRID_WGS84, site)
            }
            (SRID_GCJ02, SRID_BD09) => {
                apply_custom_transform(geometry, TransformKind::Gcj2Bd, SRID_BD09, site)
            }
            (SRID_BD09, SRID_GCJ02) => {
                apply_custom_transform(geometry, TransformKind::Bd2Gcj, SRID_GCJ02, site)
            }
            (SRID_GCJ02, _) => apply_custom_to_wgs_then_postgis(
                geometry,
                TransformKind::Gcj2Wgs,
                site,
                PostgisFnSlot::TransformGeomInt,
                &[dst_srid.into()],
            )
            .unwrap_or_else(|| error!("PostGIS function returned NULL")),
            (SRID_BD09, _) => apply_custom_to_wgs_then_postgis(
                geometry,
                TransformKind::Bd2Wgs,
                site,
                PostgisFnSlot::TransformGeomInt,
                &[dst_srid.into()],
            )
            .unwrap_or_else(|| error!("PostGIS function returned NULL")),
            (_, SRID_GCJ02) => {
                let src_geom = match src_srid_override {
                    Some(srid) => ReadyGeometry::from_owned(geometry.relabel_srid(srid)),
                    None => geometry,
                };
                let wgs = ReadyGeometry::from_owned(src_geom.call_postgis_nonnull(
                    site,
                    PostgisFnSlot::TransformGeomInt,
                    &[SRID_WGS84.into()],
                ));
                apply_custom_transform(wgs, TransformKind::Wgs2Gcj, SRID_GCJ02, site)
            }
            (_, SRID_BD09) => {
                let src_geom = match src_srid_override {
                    Some(srid) => ReadyGeometry::from_owned(geometry.relabel_srid(srid)),
                    None => geometry,
                };
                let wgs = ReadyGeometry::from_owned(src_geom.call_postgis_nonnull(
                    site,
                    PostgisFnSlot::TransformGeomInt,
                    &[SRID_WGS84.into()],
                ));
                apply_custom_transform(wgs, TransformKind::Wgs2Bd, SRID_BD09, site)
            }
            _ => {
                let src_geom = match src_srid_override {
                    Some(srid) => ReadyGeometry::from_owned(geometry.relabel_srid(srid)),
                    None => geometry,
                };
                src_geom.call_postgis_nonnull(
                    site,
                    PostgisFnSlot::TransformGeomInt,
                    &[dst_srid.into()],
                )
            }
        }
    }

    #[inline(always)]
    fn custom_srid_bytes(spec: &[u8]) -> Option<i32> {
        let trimmed = spec.trim_ascii();
        match trimmed.len() {
            4 => {
                if trimmed.eq_ignore_ascii_case(b"BD09") {
                    Some(SRID_BD09)
                } else if trimmed == b"4490" {
                    Some(4490)
                } else {
                    None
                }
            }
            5 => {
                if trimmed.eq_ignore_ascii_case(b"GCJ02") {
                    Some(SRID_GCJ02)
                } else if trimmed.eq_ignore_ascii_case(b"BD-09") {
                    Some(SRID_BD09)
                } else {
                    None
                }
            }
            6 => {
                if trimmed == b"990001" || trimmed.eq_ignore_ascii_case(b"GCJ-02") {
                    Some(SRID_GCJ02)
                } else if trimmed == b"990002" {
                    Some(SRID_BD09)
                } else {
                    None
                }
            }
            8 => {
                if trimmed.eq_ignore_ascii_case(b"CGCS2000") {
                    Some(4490)
                } else {
                    None
                }
            }
            9 => {
                if trimmed.eq_ignore_ascii_case(b"EPSG:4490")
                    || trimmed.eq_ignore_ascii_case(b"CGCS-2000")
                {
                    Some(4490)
                } else {
                    None
                }
            }
            11 => {
                if trimmed.eq_ignore_ascii_case(b"EPSG:990001") {
                    Some(SRID_GCJ02)
                } else if trimmed.eq_ignore_ascii_case(b"EPSG:990002") {
                    Some(SRID_BD09)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn transform_text(
        input: OwnedDatum,
        src_srid_override: Option<i32>,
        to_proj: &[u8],
        to_proj_datum: pg_sys::Datum,
        site: &CallSite,
    ) -> Option<OwnedDatum> {
        if let Some(dst) = custom_srid_bytes(to_proj) {
            return Some(transform_integer(input, src_srid_override, dst, site));
        }
        let geometry = ReadyGeometry::from_owned(input);
        let source = match src_srid_override {
            Some(srid) => srid,
            None => geometry.srid(),
        };
        match source {
            SRID_GCJ02 => apply_custom_to_wgs_then_postgis(
                geometry,
                TransformKind::Gcj2Wgs,
                site,
                PostgisFnSlot::TransformGeomText,
                &[to_proj_datum],
            ),
            SRID_BD09 => apply_custom_to_wgs_then_postgis(
                geometry,
                TransformKind::Bd2Wgs,
                site,
                PostgisFnSlot::TransformGeomText,
                &[to_proj_datum],
            ),
            _ => {
                let src_geom = match src_srid_override {
                    Some(srid) => ReadyGeometry::from_owned(geometry.relabel_srid(srid)),
                    None => geometry,
                };
                src_geom.call_postgis_nullable(
                    site,
                    PostgisFnSlot::TransformGeomText,
                    &[to_proj_datum],
                )
            }
        }
    }

    fn transform_from_text_integer(
        input: OwnedDatum,
        from_proj: &[u8],
        from_proj_datum: pg_sys::Datum,
        to_srid: i32,
        site: &CallSite,
    ) -> Option<OwnedDatum> {
        if let Some(src) = custom_srid_bytes(from_proj) {
            Some(transform_integer(input, Some(src), to_srid, site))
        } else if matches!(to_srid, SRID_GCJ02 | SRID_BD09) {
            let wgs = call_postgis_nullable_consuming(
                input,
                site,
                PostgisFnSlot::TransformGeomTextInt,
                &[from_proj_datum, SRID_WGS84.into()],
            )?;
            Some(transform_integer(wgs, None, to_srid, site))
        } else {
            call_postgis_nullable_consuming(
                input,
                site,
                PostgisFnSlot::TransformGeomTextInt,
                &[from_proj_datum, to_srid.into()],
            )
        }
    }

    #[inline(always)]
    unsafe fn return_optional_datum(
        fcinfo: pg_sys::FunctionCallInfo,
        result: Option<OwnedDatum>,
    ) -> pg_sys::Datum {
        match result {
            Some(datum) => {
                unsafe { (*fcinfo).isnull = false };
                datum.into_raw()
            }
            None => {
                unsafe { (*fcinfo).isnull = true };
                pg_sys::Datum::from(0usize)
            }
        }
    }

    #[unsafe(no_mangle)]
    #[doc(hidden)]
    pub extern "C" fn pg_finfo_st_eviltransform_text_wrapper() -> &'static pg_sys::Pg_finfo_record {
        pg_sys::__pgrx_function_info_v1()
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C-unwind" fn st_eviltransform_text_wrapper(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        if !fcinfo.is_null() && unsafe { (*fcinfo).nargs } == 2 {
            let args = unsafe { (*fcinfo).args.as_slice(2) };
            if !args[0].isnull && !args[1].isnull {
                if let Some((_, to_bytes)) =
                    unsafe { uncompressed_varlena_payload(args[1].value.cast_mut_ptr()) }
                    && let Some(dst_srid) = custom_srid_bytes(to_bytes)
                    && let Some(out) =
                        unsafe { try_fast_point_transform(args[0].value, None, dst_srid) }
                {
                    unsafe { (*fcinfo).isnull = false };
                    return out;
                }
            }
        }
        unsafe { st_eviltransform_text_slow(fcinfo) }
    }

    #[cold]
    #[inline(never)]
    unsafe fn st_eviltransform_text_slow(fcinfo: pg_sys::FunctionCallInfo) -> pg_sys::Datum {
        unsafe {
            pg_sys::submodules::panic::pgrx_extern_c_guard(|| {
                if fcinfo.is_null() || (*fcinfo).nargs < 2 {
                    error!("ST_EvilTransform requires 2 arguments");
                }
                let site = CallSite::from_fcinfo(fcinfo);
                let args = (*fcinfo).args.as_slice(2);
                if args[0].isnull {
                    error!("ST_EvilTransform geometry argument must not be NULL");
                }
                if args[1].isnull {
                    error!("ST_EvilTransform to_proj argument must not be NULL");
                }
                let to_text = BorrowedText::from_datum(args[1].value);
                let result = transform_text(
                    OwnedDatum::borrowed(args[0].value),
                    None,
                    to_text.as_bytes(),
                    to_text.datum,
                    &site,
                );
                return_optional_datum(fcinfo, result)
            })
        }
    }

    #[unsafe(no_mangle)]
    #[doc(hidden)]
    pub extern "C" fn pg_finfo_st_eviltransform_from_text_integer_wrapper()
    -> &'static pg_sys::Pg_finfo_record {
        pg_sys::__pgrx_function_info_v1()
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C-unwind" fn st_eviltransform_from_text_integer_wrapper(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        if !fcinfo.is_null() && unsafe { (*fcinfo).nargs } == 3 {
            let args = unsafe { (*fcinfo).args.as_slice(3) };
            if !args[0].isnull && !args[1].isnull && !args[2].isnull {
                if let Some((_, from_bytes)) =
                    unsafe { uncompressed_varlena_payload(args[1].value.cast_mut_ptr()) }
                    && let Some(src_srid) = custom_srid_bytes(from_bytes)
                {
                    let to_srid = args[2].value.value() as i32;
                    if let Some(out) = unsafe {
                        try_fast_point_transform(args[0].value, Some(src_srid), to_srid)
                    } {
                        unsafe { (*fcinfo).isnull = false };
                        return out;
                    }
                }
            }
        }
        unsafe { st_eviltransform_from_text_integer_slow(fcinfo) }
    }

    #[cold]
    #[inline(never)]
    unsafe fn st_eviltransform_from_text_integer_slow(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        unsafe {
            pg_sys::submodules::panic::pgrx_extern_c_guard(|| {
                if fcinfo.is_null() || (*fcinfo).nargs < 3 {
                    error!("ST_EvilTransform requires 3 arguments");
                }
                let site = CallSite::from_fcinfo(fcinfo);
                let args = (*fcinfo).args.as_slice(3);
                if args[0].isnull {
                    error!("ST_EvilTransform geometry argument must not be NULL");
                }
                if args[1].isnull {
                    error!("ST_EvilTransform from_proj argument must not be NULL");
                }
                if args[2].isnull {
                    error!("ST_EvilTransform to_srid argument must not be NULL");
                }
                let from_text = BorrowedText::from_datum(args[1].value);
                let to_srid = args[2].value.value() as i32;
                let result = transform_from_text_integer(
                    OwnedDatum::borrowed(args[0].value),
                    from_text.as_bytes(),
                    from_text.datum,
                    to_srid,
                    &site,
                );
                return_optional_datum(fcinfo, result)
            })
        }
    }

    #[unsafe(no_mangle)]
    #[doc(hidden)]
    pub extern "C" fn pg_finfo_st_eviltransform_from_text_wrapper()
    -> &'static pg_sys::Pg_finfo_record {
        pg_sys::__pgrx_function_info_v1()
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C-unwind" fn st_eviltransform_from_text_wrapper(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        if !fcinfo.is_null() && unsafe { (*fcinfo).nargs } == 3 {
            let args = unsafe { (*fcinfo).args.as_slice(3) };
            if !args[0].isnull && !args[1].isnull && !args[2].isnull {
                if let Some((_, from_bytes)) =
                    unsafe { uncompressed_varlena_payload(args[1].value.cast_mut_ptr()) }
                    && let Some((_, to_bytes)) =
                        unsafe { uncompressed_varlena_payload(args[2].value.cast_mut_ptr()) }
                    && let Some(src_srid) = custom_srid_bytes(from_bytes)
                    && let Some(dst_srid) = custom_srid_bytes(to_bytes)
                    && let Some(out) = unsafe {
                        try_fast_point_transform(args[0].value, Some(src_srid), dst_srid)
                    }
                {
                    unsafe { (*fcinfo).isnull = false };
                    return out;
                }
            }
        }
        unsafe { st_eviltransform_from_text_slow(fcinfo) }
    }

    #[cold]
    #[inline(never)]
    unsafe fn st_eviltransform_from_text_slow(fcinfo: pg_sys::FunctionCallInfo) -> pg_sys::Datum {
        unsafe {
            pg_sys::submodules::panic::pgrx_extern_c_guard(|| {
                if fcinfo.is_null() || (*fcinfo).nargs < 3 {
                    error!("ST_EvilTransform requires 3 arguments");
                }
                let site = CallSite::from_fcinfo(fcinfo);
                let args = (*fcinfo).args.as_slice(3);
                if args[0].isnull {
                    error!("ST_EvilTransform geometry argument must not be NULL");
                }
                if args[1].isnull {
                    error!("ST_EvilTransform from_proj argument must not be NULL");
                }
                if args[2].isnull {
                    error!("ST_EvilTransform to_proj argument must not be NULL");
                }
                let from_text = BorrowedText::from_datum(args[1].value);
                let to_text = BorrowedText::from_datum(args[2].value);
                let input = OwnedDatum::borrowed(args[0].value);
                let result = if let Some(dst) = custom_srid_bytes(to_text.as_bytes()) {
                    transform_from_text_integer(
                        input,
                        from_text.as_bytes(),
                        from_text.datum,
                        dst,
                        &site,
                    )
                } else if let Some(src) = custom_srid_bytes(from_text.as_bytes()) {
                    transform_text(input, Some(src), to_text.as_bytes(), to_text.datum, &site)
                } else {
                    call_postgis_nullable_consuming(
                        input,
                        &site,
                        PostgisFnSlot::TransformGeomTextText,
                        &[from_text.datum, to_text.datum],
                    )
                };
                return_optional_datum(fcinfo, result)
            })
        }
    }

    fn finish_jenks_collector(
        collector: JenksCollector,
        breaks: i32,
        invert: bool,
    ) -> Option<Vec<f64>> {
        match collector.into_breaks(breaks, invert) {
            Ok(result) => result,
            Err(err) => error!("{err}"),
        }
    }

    fn anynumeric_to_f64(value: AnyNumeric) -> f64 {
        match f64::try_from(value) {
            Ok(value) if value.is_finite() => value,
            Ok(value) => error!("Jenks input must be finite f64, got {value}"),
            Err(err) => error!("numeric value cannot be converted to finite f64: {err}"),
        }
    }

    macro_rules! scalar_array_jenks {
        ($values:expr, $breaks:expr, $invert:expr, $convert:expr) => {{
            if $breaks < 1 {
                error!("breaks must be greater than or equal to 1");
            }
            let convert = $convert;
            let mut collector = JenksCollector::with_hint($values.len());
            if let Ok(slice) = $values.as_slice() {
                for &v in slice {
                    if let Err(err) = collector.push(convert(v)) {
                        error!("{err}");
                    }
                }
            } else {
                for v in $values.into_iter().flatten() {
                    if let Err(err) = collector.push(convert(v)) {
                        error!("{err}");
                    }
                }
            }
            finish_jenks_collector(collector, $breaks, $invert)
        }};
    }

    #[pg_extern(immutable, parallel_safe, name = "st_jenksbins")]
    fn st_jenksbins_float8_array(values: Array<'_, f64>, breaks: i32) -> Option<Vec<f64>> {
        st_jenksbins_float8_array_invert(values, breaks, false)
    }

    #[pg_extern(immutable, parallel_safe, name = "st_jenksbins")]
    fn st_jenksbins_float8_array_invert(
        values: Array<'_, f64>,
        breaks: i32,
        invert: bool,
    ) -> Option<Vec<f64>> {
        if breaks < 1 {
            error!("breaks must be greater than or equal to 1");
        }
        if let Ok(slice) = values.as_slice() {
            match jenks::breaks_from_f64_slice(slice, breaks, invert) {
                Ok(result) => result,
                Err(err) => error!("{err}"),
            }
        } else {
            let mut collector = JenksCollector::with_hint(values.len());
            for v in values.into_iter().flatten() {
                if let Err(err) = collector.push(v) {
                    error!("{err}");
                }
            }
            finish_jenks_collector(collector, breaks, invert)
        }
    }

    #[pg_extern(immutable, parallel_safe, name = "st_jenksbins")]
    fn st_jenksbins_float4_array(values: Array<'_, f32>, breaks: i32) -> Option<Vec<f64>> {
        st_jenksbins_float4_array_invert(values, breaks, false)
    }

    #[pg_extern(immutable, parallel_safe, name = "st_jenksbins")]
    fn st_jenksbins_float4_array_invert(
        values: Array<'_, f32>,
        breaks: i32,
        invert: bool,
    ) -> Option<Vec<f64>> {
        scalar_array_jenks!(values, breaks, invert, f64::from)
    }

    #[pg_extern(immutable, parallel_safe, name = "st_jenksbins")]
    fn st_jenksbins_int8_array(values: Array<'_, i64>, breaks: i32) -> Option<Vec<f64>> {
        st_jenksbins_int8_array_invert(values, breaks, false)
    }

    #[pg_extern(immutable, parallel_safe, name = "st_jenksbins")]
    fn st_jenksbins_int8_array_invert(
        values: Array<'_, i64>,
        breaks: i32,
        invert: bool,
    ) -> Option<Vec<f64>> {
        scalar_array_jenks!(values, breaks, invert, |value| value as f64)
    }

    #[pg_extern(immutable, parallel_safe, name = "st_jenksbins")]
    fn st_jenksbins_int4_array(values: Array<'_, i32>, breaks: i32) -> Option<Vec<f64>> {
        st_jenksbins_int4_array_invert(values, breaks, false)
    }

    #[pg_extern(immutable, parallel_safe, name = "st_jenksbins")]
    fn st_jenksbins_int4_array_invert(
        values: Array<'_, i32>,
        breaks: i32,
        invert: bool,
    ) -> Option<Vec<f64>> {
        scalar_array_jenks!(values, breaks, invert, f64::from)
    }

    #[pg_extern(immutable, parallel_safe, name = "st_jenksbins")]
    fn st_jenksbins_int2_array(values: Array<'_, i16>, breaks: i32) -> Option<Vec<f64>> {
        st_jenksbins_int2_array_invert(values, breaks, false)
    }

    #[pg_extern(immutable, parallel_safe, name = "st_jenksbins")]
    fn st_jenksbins_int2_array_invert(
        values: Array<'_, i16>,
        breaks: i32,
        invert: bool,
    ) -> Option<Vec<f64>> {
        scalar_array_jenks!(values, breaks, invert, f64::from)
    }

    #[pg_extern(immutable, parallel_safe, name = "st_jenksbins")]
    fn st_jenksbins_numeric_array(values: Array<'_, AnyNumeric>, breaks: i32) -> Option<Vec<f64>> {
        st_jenksbins_numeric_array_invert(values, breaks, false)
    }

    #[pg_extern(immutable, parallel_safe, name = "st_jenksbins")]
    fn st_jenksbins_numeric_array_invert(
        values: Array<'_, AnyNumeric>,
        breaks: i32,
        invert: bool,
    ) -> Option<Vec<f64>> {
        if breaks < 1 {
            error!("breaks must be greater than or equal to 1");
        }
        let mut collector = JenksCollector::with_hint(values.len());
        for v in values.into_iter().flatten() {
            if let Err(err) = collector.push(anynumeric_to_f64(v)) {
                error!("{err}");
            }
        }
        finish_jenks_collector(collector, breaks, invert)
    }

    #[cold]
    #[inline(never)]
    unsafe fn jenks_in_agg_memory_context<
        R,
        F: FnOnce(&mut pgrx::PgMemoryContexts) -> R
            + std::panic::UnwindSafe
            + std::panic::RefUnwindSafe,
    >(
        fcinfo: pg_sys::FunctionCallInfo,
        f: F,
    ) -> R {
        let memory_context = if fcinfo.is_null() {
            unsafe { pg_sys::CurrentMemoryContext }
        } else {
            let mut agg_mcxt = ptr::null_mut();
            let is_agg = unsafe { pg_sys::AggCheckCallContext(fcinfo, &mut agg_mcxt) };
            if is_agg == 0 {
                error!("Cannot access Aggregate memory contexts when not an aggregate.");
            }
            agg_mcxt
        };
        unsafe { pgrx::PgMemoryContexts::For(memory_context).switch_to(f) }
    }

    #[inline(always)]
    unsafe fn jenks_fast_in_memory_context<
        R,
        F: FnOnce(&mut pgrx::PgMemoryContexts) -> R
            + std::panic::UnwindSafe
            + std::panic::RefUnwindSafe,
    >(
        fcinfo: pg_sys::FunctionCallInfo,
        f: F,
    ) -> R {
        if !fcinfo.is_null() && unsafe { (*fcinfo).nargs } >= 1 {
            let arg0 = unsafe { (*fcinfo).args.as_slice(1)[0] };
            if !arg0.isnull && !arg0.value.is_null() {
                return f(&mut pgrx::PgMemoryContexts::CurrentMemoryContext);
            }
        }
        unsafe { jenks_in_agg_memory_context(fcinfo, f) }
    }

    #[derive(Clone, Default)]
    struct JenksBinsState {
        counts: JenksCounts,
        breaks: i32,
        invert: bool,
        initialized: bool,
    }

    impl JenksBinsState {
        #[inline(always)]
        fn add_value(
            &mut self,
            value: Option<f64>,
            breaks: Option<i32>,
            invert: Option<bool>,
        ) {
            let breaks = breaks.unwrap_or_else(|| error!("breaks must not be NULL"));
            let invert =
                invert.unwrap_or_else(|| error!("ST_JenksBins invert argument must not be NULL"));
            if self.initialized {
                if self.breaks != breaks || self.invert != invert {
                    error!("ST_JenksBins aggregate breaks and invert arguments must be constant");
                }
            } else {
                if breaks < 1 {
                    error!("breaks must be greater than or equal to 1");
                }
                self.breaks = breaks;
                self.invert = invert;
                self.initialized = true;
            }
            if let Some(value) = value {
                if let Err(err) = self.counts.push(value) {
                    error!("{err}");
                }
            }
        }

        fn finalize(&self) -> Option<Vec<f64>> {
            if !self.initialized {
                return None;
            }
            match jenks::breaks_from_counts(&self.counts, self.breaks, self.invert) {
                Ok(result) => result,
                Err(err) => error!("{err}"),
            }
        }
    }

    #[cold]
    #[inline(never)]
    unsafe fn jb_f8_state_slow(
        fcinfo: pg_sys::FunctionCallInfo,
        has_invert: bool,
    ) -> pg_sys::Datum {
        unsafe {
            pg_sys::submodules::panic::pgrx_extern_c_guard(|| {
                let expected = if has_invert { 4 } else { 3 };
                if fcinfo.is_null() || ((*fcinfo).nargs as usize) < expected {
                    error!("ST_JenksBins aggregate state expects {expected} arguments");
                }
                let args = (*fcinfo).args.as_slice(expected);
                let state_datum = if !args[0].isnull && !args[0].value.is_null() {
                    args[0].value
                } else {
                    let mut agg_mcxt = ptr::null_mut();
                    let is_agg = pg_sys::AggCheckCallContext(fcinfo, &mut agg_mcxt);
                    if is_agg == 0 {
                        error!("Cannot access Aggregate memory contexts when not an aggregate.");
                    }
                    let ptr = pgrx::PgMemoryContexts::For(agg_mcxt)
                        .leak_and_drop_on_delete(JenksBinsState::default());
                    pg_sys::Datum::from(ptr)
                };
                let state = &mut *state_datum.cast_mut_ptr::<JenksBinsState>();
                let value = if args[1].isnull {
                    None
                } else {
                    Some(datum_to_f64(args[1].value))
                };
                let breaks = if args[2].isnull {
                    None
                } else {
                    Some(args[2].value.value() as i32)
                };
                let invert = if !has_invert {
                    Some(false)
                } else if args[3].isnull {
                    None
                } else {
                    Some(args[3].value.value() != 0)
                };
                state.add_value(value, breaks, invert);
                (*fcinfo).isnull = false;
                state_datum
            })
        }
    }

    unsafe fn jb_f8_finalize_impl(fcinfo: pg_sys::FunctionCallInfo) -> pg_sys::Datum {
        unsafe {
            pg_sys::submodules::panic::pgrx_extern_c_guard(|| {
                if fcinfo.is_null() || (*fcinfo).nargs < 1 {
                    if !fcinfo.is_null() {
                        (*fcinfo).isnull = true;
                    }
                    return pg_sys::Datum::from(0usize);
                }
                let arg0 = (*fcinfo).args.as_slice(1)[0];
                if arg0.isnull || arg0.value.is_null() {
                    (*fcinfo).isnull = true;
                    return pg_sys::Datum::from(0usize);
                }
                let state = &*arg0.value.cast_mut_ptr::<JenksBinsState>();
                match state.finalize() {
                    Some(vec) => match vec.into_datum() {
                        Some(datum) => {
                            (*fcinfo).isnull = false;
                            datum
                        }
                        None => {
                            (*fcinfo).isnull = true;
                            pg_sys::Datum::from(0usize)
                        }
                    },
                    None => {
                        (*fcinfo).isnull = true;
                        pg_sys::Datum::from(0usize)
                    }
                }
            })
        }
    }

    #[unsafe(no_mangle)]
    #[doc(hidden)]
    pub extern "C" fn pg_finfo_jb_f_8_jb_f_8_state_wrapper() -> &'static pg_sys::Pg_finfo_record {
        pg_sys::__pgrx_function_info_v1()
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C-unwind" fn jb_f_8_jb_f_8_state_wrapper(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        if !fcinfo.is_null() && unsafe { (*fcinfo).nargs } == 3 {
            let args = unsafe { (*fcinfo).args.as_slice(3) };
            let state_arg = args[0];
            let val_arg = args[1];
            let breaks_arg = args[2];
            if !state_arg.isnull && !state_arg.value.is_null() && !breaks_arg.isnull {
                let state = unsafe { &mut *state_arg.value.cast_mut_ptr::<JenksBinsState>() };
                let breaks = breaks_arg.value.value() as i32;
                if state.initialized && state.breaks == breaks && !state.invert {
                    if val_arg.isnull {
                        unsafe { (*fcinfo).isnull = false };
                        return state_arg.value;
                    }
                    let val = unsafe { datum_to_f64(val_arg.value) };
                    if state.counts.push_no_grow(val) {
                        unsafe { (*fcinfo).isnull = false };
                        return state_arg.value;
                    }
                }
            }
        }
        unsafe { jb_f8_state_slow(fcinfo, false) }
    }

    #[unsafe(no_mangle)]
    #[doc(hidden)]
    pub extern "C" fn pg_finfo_jb_f_8_jb_f_8_finalize_wrapper()
    -> &'static pg_sys::Pg_finfo_record {
        pg_sys::__pgrx_function_info_v1()
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C-unwind" fn jb_f_8_jb_f_8_finalize_wrapper(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        unsafe { jb_f8_finalize_impl(fcinfo) }
    }

    #[unsafe(no_mangle)]
    #[doc(hidden)]
    pub extern "C" fn pg_finfo_jb_f_8_inv_jb_f_8_inv_state_wrapper()
    -> &'static pg_sys::Pg_finfo_record {
        pg_sys::__pgrx_function_info_v1()
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C-unwind" fn jb_f_8_inv_jb_f_8_inv_state_wrapper(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        if !fcinfo.is_null() && unsafe { (*fcinfo).nargs } == 4 {
            let args = unsafe { (*fcinfo).args.as_slice(4) };
            let state_arg = args[0];
            let val_arg = args[1];
            let breaks_arg = args[2];
            let invert_arg = args[3];
            if !state_arg.isnull
                && !state_arg.value.is_null()
                && !breaks_arg.isnull
                && !invert_arg.isnull
            {
                let state = unsafe { &mut *state_arg.value.cast_mut_ptr::<JenksBinsState>() };
                let breaks = breaks_arg.value.value() as i32;
                let invert = invert_arg.value.value() != 0;
                if state.initialized && state.breaks == breaks && state.invert == invert {
                    if val_arg.isnull {
                        unsafe { (*fcinfo).isnull = false };
                        return state_arg.value;
                    }
                    let val = unsafe { datum_to_f64(val_arg.value) };
                    if state.counts.push_no_grow(val) {
                        unsafe { (*fcinfo).isnull = false };
                        return state_arg.value;
                    }
                }
            }
        }
        unsafe { jb_f8_state_slow(fcinfo, true) }
    }

    #[unsafe(no_mangle)]
    #[doc(hidden)]
    pub extern "C" fn pg_finfo_jb_f_8_inv_jb_f_8_inv_finalize_wrapper()
    -> &'static pg_sys::Pg_finfo_record {
        pg_sys::__pgrx_function_info_v1()
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C-unwind" fn jb_f_8_inv_jb_f_8_inv_finalize_wrapper(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        unsafe { jb_f8_finalize_impl(fcinfo) }
    }

    #[derive(AggregateName)]
    #[aggregate_name = "st_jenksbins"]
    struct JbNum;

    #[pg_aggregate]
    impl Aggregate<JbNum> for JbNum {
        type Args = (Option<AnyNumeric>, Option<i32>);
        type State = Internal;
        type Finalize = Option<Vec<f64>>;

        fn state(
            mut current: Self::State,
            (value, breaks): Self::Args,
            _fcinfo: pg_sys::FunctionCallInfo,
        ) -> Self::State {
            let state = unsafe { current.get_or_insert_default::<JenksBinsState>() };
            state.add_value(value.map(anynumeric_to_f64), breaks, Some(false));
            current
        }

        fn finalize(
            current: Self::State,
            _direct_args: Self::OrderedSetArgs,
            _fcinfo: pg_sys::FunctionCallInfo,
        ) -> Self::Finalize {
            unsafe { current.get::<JenksBinsState>() }.and_then(|state| state.finalize())
        }

        #[inline(always)]
        unsafe fn in_memory_context<
            R,
            F: FnOnce(&mut pgrx::PgMemoryContexts) -> R
                + std::panic::UnwindSafe
                + std::panic::RefUnwindSafe,
        >(
            fcinfo: pg_sys::FunctionCallInfo,
            f: F,
        ) -> R {
            unsafe { jenks_fast_in_memory_context(fcinfo, f) }
        }
    }

    #[derive(AggregateName)]
    #[aggregate_name = "st_jenksbins"]
    struct JbNumInv;

    #[pg_aggregate]
    impl Aggregate<JbNumInv> for JbNumInv {
        type Args = (Option<AnyNumeric>, Option<i32>, Option<bool>);
        type State = Internal;
        type Finalize = Option<Vec<f64>>;

        fn state(
            mut current: Self::State,
            (value, breaks, invert): Self::Args,
            _fcinfo: pg_sys::FunctionCallInfo,
        ) -> Self::State {
            let state = unsafe { current.get_or_insert_default::<JenksBinsState>() };
            state.add_value(value.map(anynumeric_to_f64), breaks, invert);
            current
        }

        fn finalize(
            current: Self::State,
            _direct_args: Self::OrderedSetArgs,
            _fcinfo: pg_sys::FunctionCallInfo,
        ) -> Self::Finalize {
            unsafe { current.get::<JenksBinsState>() }.and_then(|state| state.finalize())
        }

        #[inline(always)]
        unsafe fn in_memory_context<
            R,
            F: FnOnce(&mut pgrx::PgMemoryContexts) -> R
                + std::panic::UnwindSafe
                + std::panic::RefUnwindSafe,
        >(
            fcinfo: pg_sys::FunctionCallInfo,
            f: F,
        ) -> R {
            unsafe { jenks_fast_in_memory_context(fcinfo, f) }
        }
    }

    extension_sql!(
        r#"
        CREATE FUNCTION st_eviltransform(geom anyelement, dst_srid integer) RETURNS anyelement
        LANGUAGE c IMMUTABLE STRICT PARALLEL SAFE
        AS 'MODULE_PATHNAME', 'st_eviltransform_integer_wrapper';

        CREATE FUNCTION st_eviltransform(geom geometry, to_proj text) RETURNS geometry
        LANGUAGE c IMMUTABLE STRICT PARALLEL SAFE
        AS 'MODULE_PATHNAME', 'st_eviltransform_text_wrapper';

        CREATE FUNCTION st_eviltransform(geom geometry, from_proj text, to_srid integer) RETURNS geometry
        LANGUAGE c IMMUTABLE STRICT PARALLEL SAFE
        AS 'MODULE_PATHNAME', 'st_eviltransform_from_text_integer_wrapper';

        CREATE FUNCTION st_eviltransform(geom geometry, from_proj text, to_proj text) RETURNS geometry
        LANGUAGE c IMMUTABLE STRICT PARALLEL SAFE
        AS 'MODULE_PATHNAME', 'st_eviltransform_from_text_wrapper';

        CREATE FUNCTION "jb_f_8_jb_f_8_state"(
            "this" internal,
            "arg_one" double precision,
            "arg_two" INT
        ) RETURNS internal
        LANGUAGE c
        AS 'MODULE_PATHNAME', 'jb_f_8_jb_f_8_state_wrapper';

        CREATE FUNCTION "jb_f_8_jb_f_8_finalize"(
            "this" internal
        ) RETURNS double precision[]
        LANGUAGE c
        AS 'MODULE_PATHNAME', 'jb_f_8_jb_f_8_finalize_wrapper';

        CREATE AGGREGATE st_jenksbins (
            double precision,
            INT
        )
        (
            SFUNC = "jb_f_8_jb_f_8_state",
            STYPE = internal,
            FINALFUNC = "jb_f_8_jb_f_8_finalize"
        );

        CREATE FUNCTION "jb_f_8_inv_jb_f_8_inv_state"(
            "this" internal,
            "arg_one" double precision,
            "arg_two" INT,
            "arg_three" bool
        ) RETURNS internal
        LANGUAGE c
        AS 'MODULE_PATHNAME', 'jb_f_8_inv_jb_f_8_inv_state_wrapper';

        CREATE FUNCTION "jb_f_8_inv_jb_f_8_inv_finalize"(
            "this" internal
        ) RETURNS double precision[]
        LANGUAGE c
        AS 'MODULE_PATHNAME', 'jb_f_8_inv_jb_f_8_inv_finalize_wrapper';

        CREATE AGGREGATE st_jenksbins (
            double precision,
            INT,
            bool
        )
        (
            SFUNC = "jb_f_8_inv_jb_f_8_inv_state",
            STYPE = internal,
            FINALFUNC = "jb_f_8_inv_jb_f_8_inv_finalize"
        );

        CREATE FUNCTION eviltransform_internal.__parse_custom_srid(spec text)
        RETURNS integer
        LANGUAGE SQL
        IMMUTABLE STRICT PARALLEL SAFE
        AS $$
        SELECT CASE upper(trim(spec))
          WHEN '990001' THEN 990001
          WHEN 'EPSG:990001' THEN 990001
          WHEN 'GCJ02' THEN 990001
          WHEN 'GCJ-02' THEN 990001
          WHEN '990002' THEN 990002
          WHEN 'EPSG:990002' THEN 990002
          WHEN 'BD09' THEN 990002
          WHEN 'BD-09' THEN 990002
          WHEN '4490' THEN 4490
          WHEN 'EPSG:4490' THEN 4490
          WHEN 'CGCS2000' THEN 4490
          WHEN 'CGCS-2000' THEN 4490
          ELSE NULL
        END;
        $$;

        "#,
        name = "st_eviltransform_sql",
        requires = [st_eviltransform_ewkb_internal]
    );

    #[cfg(any(test, feature = "pg_test"))]
    #[pg_schema]
    mod tests {
        use pgrx::prelude::*;

        #[pg_test(error = "ST_EvilTransform requires a PostGIS geometry")]
        fn test_rejects_non_geometry_before_pointer_access() {
            Spi::run("SELECT ST_EvilTransform(42, 990001)").unwrap();
        }

        #[pg_test]
        fn test_geometry_domain_preserves_type_and_coordinates() {
            Spi::run("CREATE DOMAIN test_geometry AS geometry").unwrap();
            assert_eq!(Spi::get_one::<bool>(
                "SELECT pg_typeof(ST_EvilTransform(g, 990001)) = 'test_geometry'::regtype AND ST_AsEWKB(ST_EvilTransform(g, 990001)) = ST_AsEWKB(ST_EvilTransform(g::geometry, 990001)) FROM (SELECT 'SRID=4326;POINT(120 30)'::test_geometry AS g) t"
            ).unwrap(), Some(true));
        }

        #[pg_test]
        fn test_integer_overload_to_gcj02() {
            // The legacy reference uses a different earth radius; compare coordinates,
            // at the same tolerance as the core reference tests, rather than WKT text.
            let got = Spi::get_one::<bool>(
                "SELECT ST_SRID(g) = 990001 AND abs(ST_X(g) - 120.004660445597) < 1e-6 AND abs(ST_Y(g) - 29.997534331696) < 1e-6 FROM (SELECT ST_EvilTransform('SRID=4326;POINT(120 30)'::geometry, 990001) AS g) t",
            )
            .expect("SPI failed")
            .expect("no row returned");

            assert!(got);
        }

        #[pg_test]
        fn test_delegates_to_st_transform_for_standard_srids() {
            let got = Spi::get_one::<bool>(
                "SELECT ST_AsEWKB(ST_EvilTransform(ST_SetSRID('POINT(120 30)'::geometry, 4326), 3857)) = ST_AsEWKB(ST_Transform(ST_SetSRID('POINT(120 30)'::geometry, 4326), 3857))",
            )
            .expect("SPI failed")
            .expect("no row returned");

            assert!(got);
        }

        #[pg_test]
        fn test_cgcs2000_integer_delegates_to_postgis() {
            for sql in [
                "SELECT ST_AsEWKB(ST_EvilTransform(ST_SetSRID('POINT(120 30)'::geometry, 4326), 4490)) = ST_AsEWKB(ST_Transform(ST_SetSRID('POINT(120 30)'::geometry, 4326), 4490))",
                "SELECT ST_AsEWKB(ST_EvilTransform(ST_SetSRID('POINT(120 30)'::geometry, 4490), 4326)) = ST_AsEWKB(ST_Transform(ST_SetSRID('POINT(120 30)'::geometry, 4490), 4326))",
            ] {
                let got = Spi::get_one::<bool>(sql)
                    .expect("SPI failed")
                    .expect("no row returned");
                assert!(got, "{sql}");
            }
        }

        #[pg_test]
        fn test_cgcs2000_destination_aliases() {
            for alias in ["CGCS2000", "CGCS-2000", "4490", "EPSG:4490"] {
                let sql = format!(
                    "SELECT ST_SRID(ST_EvilTransform(g, '{alias}')) = 4490 AND ST_AsEWKB(ST_EvilTransform(g, '{alias}')) = ST_AsEWKB(ST_EvilTransform(g, 4490)) FROM (SELECT ST_SetSRID('POINT(120 30)'::geometry, 4326) AS g) AS t"
                );
                let got = Spi::get_one::<bool>(&sql)
                    .expect("SPI failed")
                    .expect("no row returned");
                assert!(got, "{sql}");
            }
        }

        #[pg_test]
        fn test_cgcs2000_named_source_and_custom_crs() {
            for sql in [
                "SELECT ST_AsEWKB(ST_EvilTransform('POINT(120 30)'::geometry, 'CGCS2000', 4326)) = ST_AsEWKB(ST_Transform(ST_SetSRID('POINT(120 30)'::geometry, 4490), 4326))",
                "SELECT ST_AsEWKB(ST_EvilTransform('POINT(120 30)'::geometry, 'EPSG:4490', 'GCJ02')) = ST_AsEWKB(ST_EvilTransform(ST_SetSRID('POINT(120 30)'::geometry, 4490), 990001))",
                "SELECT ST_AsEWKB(ST_EvilTransform('POINT(120 30)'::geometry, 'CGCS-2000', 990002)) = ST_AsEWKB(ST_EvilTransform(ST_SetSRID('POINT(120 30)'::geometry, 4490), 990002))",
                "SELECT ST_AsEWKB(ST_EvilTransform('POINT(120 30)'::geometry, 'GCJ02', 'CGCS2000')) = ST_AsEWKB(ST_EvilTransform(ST_SetSRID('POINT(120 30)'::geometry, 990001), 4490))",
                "SELECT ST_AsEWKB(ST_EvilTransform('POINT(120 30)'::geometry, 'BD09', 'EPSG:4490')) = ST_AsEWKB(ST_EvilTransform(ST_SetSRID('POINT(120 30)'::geometry, 990002), 4490))",
            ] {
                let got = Spi::get_one::<bool>(sql)
                    .expect("SPI failed")
                    .expect("no row returned");
                assert!(got, "{sql}");
            }
        }

        #[pg_test]
        fn test_text_to_proj_overload_custom_target() {
            let got = Spi::get_one::<i32>(&format!(
                "SELECT ST_SRID(ST_EvilTransform(ST_SetSRID('POINT(120 30)'::geometry, {}), 'GCJ02'))",
                super::SRID_WGS84
            ))
            .expect("SPI failed")
            .expect("no row returned");

            assert_eq!(got, super::SRID_GCJ02);
        }

        #[pg_test]
        fn test_from_proj_to_srid_overload_custom_target() {
            let got = Spi::get_one::<i32>(
                "SELECT ST_SRID(ST_EvilTransform('POINT(120 30)'::geometry, 'EPSG:4326', 990002))",
            )
            .expect("SPI failed")
            .expect("no row returned");

            assert_eq!(got, super::SRID_BD09);
        }

        #[pg_test]
        fn test_source_geometry_not_mutated() {
            Spi::run(
                "DO $$
                DECLARE source geometry := 'SRID=4326;POINT(120 30)'::geometry;
                        first geometry;
                        second geometry;
                BEGIN
                  first := ST_EvilTransform(source, 990001);
                  second := ST_EvilTransform(source, 990001);
                  IF ST_X(source) <> 120 OR ST_Y(source) <> 30
                    OR abs(ST_X(first) - 120.004660445597) > 1e-6
                    OR abs(ST_X(second) - 120.004660445597) > 1e-6 THEN
                    RAISE EXCEPTION 'custom transform mutated borrowed input';
                  END IF;
                END $$",
            )
            .unwrap();
            Spi::run(&format!(
                "CREATE TEMP TABLE t AS SELECT ST_SetSRID('POINT(120 30)'::geometry, {}) AS g",
                super::SRID_WGS84
            ))
            .expect("failed to create temp table");

            let _ = Spi::get_one::<String>(&format!(
                "SELECT encode(ST_AsEWKB(ST_EvilTransform(g, {})), 'hex') FROM t",
                super::SRID_BD09
            ))
            .expect("transform query failed");

            let original = Spi::get_one::<String>("SELECT ST_AsText(g) FROM t")
                .expect("readback failed")
                .expect("no original geometry");

            assert_eq!(original, "POINT(120 30)");
        }

        #[pg_test]
        fn test_transformed_bbox_and_ordinates() {
            Spi::run(
                "DO $$
                DECLARE wkt text; source geometry; output geometry; pair record;
                BEGIN
                  FOREACH wkt IN ARRAY ARRAY[
                    'POINT(120 30)', 'POINT Z(120 30 7)',
                    'POINT M(120 30 8)', 'POINT ZM(120 30 7 8)',
                    'LINESTRING(120 30,121 31)',
                    'LINESTRING Z(120 30 7,121 31 9)',
                    'LINESTRING M(120 30 8,121 31 10)',
                    'LINESTRING ZM(120 30 7 8,121 31 9 10)',
                    'POINT EMPTY', 'LINESTRING EMPTY',
                    'MULTILINESTRING((120 30,121 31),(122 32,123 33))',
                    'GEOMETRYCOLLECTION(POINT(120 30),LINESTRING(121 31,122 32))'
                  ] LOOP
                    source := ST_GeomFromText(wkt, 4326);
                    output := ST_EvilTransform(source, 990001);
                    IF ST_GeometryType(output) <> ST_GeometryType(source)
                       OR ST_Zmflag(output) <> ST_Zmflag(source)
                       OR ST_NPoints(output) <> ST_NPoints(source)
                       OR ST_IsEmpty(output) <> ST_IsEmpty(source)
                       OR ST_SRID(output) <> 990001 THEN
                      RAISE EXCEPTION 'geometry structure changed: %', wkt;
                    END IF;
                    FOR pair IN
                      SELECT a.geom original, b.geom transformed
                      FROM ST_DumpPoints(source) a JOIN ST_DumpPoints(output) b USING (path)
                    LOOP
                      IF ST_Z(pair.original) IS DISTINCT FROM ST_Z(pair.transformed)
                         OR ST_M(pair.original) IS DISTINCT FROM ST_M(pair.transformed)
                         OR NOT (output && pair.transformed)
                         OR NOT (output &&& pair.transformed) THEN
                        RAISE EXCEPTION 'ordinates or cached bounds changed: %', wkt;
                      END IF;
                    END LOOP;
                  END LOOP;
                END $$",
            )
            .unwrap();
            assert_eq!(Spi::get_one::<bool>(
                "WITH transformed AS (SELECT ST_EvilTransform('SRID=4326;LINESTRING ZM (120 30 7 8,121 31 9 10)'::geometry, 990001) AS g)
                 SELECT ST_Covers(ST_Envelope(g), ST_Force2D(g))
                   AND ST_XMin(g::box3d) > 120.004
                   AND ST_Z(ST_StartPoint(g)) = 7 AND ST_M(ST_EndPoint(g)) = 10
                   AND ST_SRID(g) = 990001 FROM transformed"
            ).unwrap(), Some(true));
        }

        #[pg_test]
        fn test_explicit_source_overrides_geometry_srid() {
            for sql in [
                "SELECT abs(ST_X(g) - 120.004660445597) < 1e-6 AND ST_SRID(g) = 990001 FROM (SELECT ST_EvilTransform('SRID=3857;POINT(120 30)'::geometry, 'EPSG:4326', 990001) AS g) t",
                "SELECT ST_X(g) = 120 AND ST_Y(g) = 30 AND ST_SRID(g) = 990001 FROM (SELECT ST_EvilTransform('SRID=3857;POINT(120 30)'::geometry, 'GCJ02', 'GCJ02') AS g) t",
                "SELECT ST_IsEmpty(ST_EvilTransform('SRID=4326;GEOMETRYCOLLECTION EMPTY'::geometry, 'BD09'))",
                "SELECT ST_EvilTransform('POINT(120 30)'::geometry, '+proj=longlat +datum=WGS84 +no_defs') IS NULL",
                "SELECT ST_EvilTransform('POINT(120 30)'::geometry, 'EPSG:4326', 0) IS NULL",
                "SELECT ST_EvilTransform(NULL::geometry, 'GCJ02') IS NULL",
            ] {
                assert_eq!(Spi::get_one::<bool>(sql).unwrap(), Some(true), "{sql}");
            }
        }

        #[pg_test]
        fn test_toasted_geometry_and_identity_lifetime() {
            Spi::run("CREATE TEMP TABLE toasted_geometry(g geometry);
                ALTER TABLE toasted_geometry ALTER COLUMN g SET STORAGE EXTERNAL;
                INSERT INTO toasted_geometry SELECT ST_SetSRID(ST_MakeLine(ST_MakePoint(120 + i * 0.000001, 30 + i * 0.000001)), 4326) FROM generate_series(1, 5000) i").unwrap();
            assert_eq!(
                Spi::get_one::<bool>(
                    "SELECT pg_column_size(g) > 8000
                   AND ST_NPoints(ST_EvilTransform(g, 990001)) = 5000
                   AND ST_AsEWKB(ST_EvilTransform(g, 4326)) = ST_AsEWKB(g)
                   AND ST_X(ST_StartPoint(g)) = 120.000001
                 FROM toasted_geometry"
                )
                .unwrap(),
                Some(true)
            );
        }

        #[pg_test]
        fn test_direct_gcj_bd_mode_matches_core_transform() {
            let got = Spi::get_one::<bool>(
                "SELECT ST_AsEWKB(ST_EvilTransform(ST_SetSRID('POINT(120 30)'::geometry, 990001), 990002)) = ST_AsEWKB(ST_SetSRID(ST_GeomFromEWKB(eviltransform_internal.__st_eviltransform_ewkb(ST_AsEWKB(ST_SetSRID('POINT(120 30)'::geometry, 990001)), 5)), 990002))",
            )
            .expect("SPI failed")
            .expect("no row returned");

            assert!(got);
        }

        #[pg_test]
        fn test_jenksbins_array_overloads() {
            for sql in [
                "SELECT ST_JenksBins(ARRAY[1, 2, NULL, 10, 11]::numeric[], 2) = ARRAY[2, 11]::double precision[]",
                "SELECT ST_JenksBins(ARRAY[1, 2, NULL, 10, 11]::double precision[], 2) = ARRAY[2, 11]::double precision[]",
                "SELECT ST_JenksBins(ARRAY[1, 2, NULL, 10, 11]::real[], 2) = ARRAY[2, 11]::double precision[]",
                "SELECT ST_JenksBins(ARRAY[1, 2, NULL, 10, 11]::smallint[], 2) = ARRAY[2, 11]::double precision[]",
                "SELECT ST_JenksBins(ARRAY[1, 2, NULL, 10, 11]::integer[], 2) = ARRAY[2, 11]::double precision[]",
                "SELECT ST_JenksBins(ARRAY[1, 2, NULL, 10, 11]::bigint[], 2) = ARRAY[2, 11]::double precision[]",
            ] {
                let got = Spi::get_one::<bool>(sql)
                    .expect("SPI failed")
                    .expect("no row returned");
                assert!(got, "{sql}");
            }
        }

        #[pg_test]
        fn test_jenksbins_array_nulls_and_inverted_edges() {
            for ty in [
                "double precision",
                "real",
                "bigint",
                "integer",
                "smallint",
                "numeric",
            ] {
                let sql = format!(
                    "SELECT ST_JenksBins(NULL::{ty}[], 2) IS NULL
                       AND ST_JenksBins(ARRAY[]::{ty}[], 2) IS NULL
                       AND ST_JenksBins(ARRAY[NULL, NULL]::{ty}[], 2) IS NULL
                       AND ST_JenksBins(ARRAY[1, 1, NULL, 2, 50, 51]::{ty}[], 2, true) = ARRAY[1,50]::double precision[]"
                );
                assert_eq!(Spi::get_one::<bool>(&sql).unwrap(), Some(true), "{sql}");
            }
        }

        #[pg_test]
        fn test_jenksbins_aggregate_matches_array() {
            let got = Spi::get_one::<bool>(
                "WITH data(value) AS (
                   SELECT unnest(ARRAY[1, 1, 2, 2, 10, 11, NULL]::double precision[])
                 )
                 SELECT ST_JenksBins(value, 2) = ST_JenksBins(array_agg(value), 2)
                 FROM data",
            )
            .expect("SPI failed")
            .expect("no row returned");
            assert!(got);
        }

        #[pg_test]
        fn test_jenksbins_numeric_aggregate_and_invert() {
            let got = Spi::get_one::<bool>(
                "WITH data(value) AS (
                   SELECT unnest(ARRAY[1, 2, 3, 10, 11, 12]::numeric[])
                 )
                 SELECT ST_JenksBins(value, 2, true) = ARRAY[1, 10]::double precision[]
                 FROM data",
            )
            .expect("SPI failed")
            .expect("no row returned");
            assert!(got);
        }

        #[pg_test]
        fn test_jenksbins_duplicate_heavy_large_aggregate() {
            let got = Spi::get_one::<bool>(
                "WITH data AS (
                   SELECT (g % 100)::double precision AS value
                   FROM generate_series(1, 10000) AS g
                 )
                 SELECT cardinality(ST_JenksBins(value, 5)) = 5
                 FROM data",
            )
            .expect("SPI failed")
            .expect("no row returned");
            assert!(got);
        }

        #[pg_test]
        fn test_parallel_query_all_overloads() {
            Spi::run(
                "DO $$
                DECLARE
                  s1 double precision;
                  s2 double precision;
                  s3 double precision;
                  s4 double precision;
                  s5 double precision;
                BEGIN
                  IF current_setting('server_version_num')::int >= 160000 THEN
                    PERFORM set_config('debug_parallel_query', 'on', true);
                  ELSE
                    PERFORM set_config('force_parallel_mode', 'on', true);
                  END IF;
                  CREATE TEMP TABLE par_pts AS
                    SELECT ST_SetSRID(ST_MakePoint(120 + g * 0.0001, 30 + g * 0.0001), 4326) AS g
                    FROM generate_series(1, 200) AS g;
                  SELECT sum(ST_X(ST_EvilTransform(g, 990001))) INTO s1 FROM par_pts;
                  SELECT sum(ST_X(ST_EvilTransform(g, 'BD09'))) INTO s2 FROM par_pts;
                  SELECT sum(ST_X(ST_EvilTransform(g, 'EPSG:4326', 990001))) INTO s3 FROM par_pts;
                  SELECT sum(ST_X(ST_EvilTransform(g, 'EPSG:4326', 'BD09'))) INTO s4 FROM par_pts;
                  SELECT sum(ST_X(ST_EvilTransform(ST_EvilTransform(g, 990002), 3857))) INTO s5 FROM par_pts;
                  IF abs(s1 - s3) > 1e-6 OR abs(s2 - s4) > 1e-6 OR s5 IS NULL OR s5 <= 0 THEN
                    RAISE EXCEPTION 'parallel query mismatch: %, %, %, %, %', s1, s2, s3, s4, s5;
                  END IF;
                END $$",
            )
            .unwrap();
        }

        #[pg_test]
        fn test_polygon_collection_curve_and_point_bbox_transforms() {
            Spi::run(
                "DO $$
                DECLARE wkt text; source geometry; output geometry; pair record;
                BEGIN
                  FOREACH wkt IN ARRAY ARRAY[
                    'POLYGON((120 30,121 30,121 31,120 31,120 30),(120.2 30.2,120.8 30.2,120.8 30.8,120.2 30.8,120.2 30.2))',
                    'MULTIPOLYGON(((120 30,121 30,121 31,120 30)),((121.5 31.5,122 31.5,122 32,121.5 31.5)))',
                    'MULTIPOINT Z ((120 30 5),(121 31 6))',
                    'CIRCULARSTRING(120 30,120.5 30.5,121 30)',
                    'CURVEPOLYGON(CIRCULARSTRING(120 30,120.5 30.5,121 30,120.5 29.5,120 30))',
                    'TRIANGLE((120 30,121 30,120.5 31,120 30))',
                    'POLYHEDRALSURFACE Z (((120 30 0,121 30 0,121 31 1,120 31 1,120 30 0)))',
                    'TIN Z (((120 30 0,121 30 0,120.5 31 1,120 30 0)))'
                  ] LOOP
                    source := PostGIS_AddBBox(ST_GeomFromText(wkt, 4326));
                    output := ST_EvilTransform(source, 990001);
                    IF ST_GeometryType(output) <> ST_GeometryType(source)
                       OR ST_Zmflag(output) <> ST_Zmflag(source)
                       OR ST_NPoints(output) <> ST_NPoints(source)
                       OR ST_SRID(output) <> 990001 THEN
                      RAISE EXCEPTION 'geometry structure changed: %', wkt;
                    END IF;
                    FOR pair IN
                      SELECT a.geom original, b.geom transformed
                      FROM ST_DumpPoints(source) a JOIN ST_DumpPoints(output) b USING (path)
                    LOOP
                      IF ST_Z(pair.original) IS DISTINCT FROM ST_Z(pair.transformed)
                         OR NOT (output && pair.transformed)
                         OR NOT (output &&& pair.transformed) THEN
                        RAISE EXCEPTION 'ordinates or cached bounds changed: %', wkt;
                      END IF;
                    END LOOP;
                  END LOOP;
                  source := PostGIS_AddBBox('SRID=4326;POINT(120 30)'::geometry);
                  output := ST_EvilTransform(source, 990001);
                  IF NOT (output && ST_MakePoint(ST_X(output), ST_Y(output)))
                     OR ST_SRID(output) <> 990001 THEN
                    RAISE EXCEPTION 'point with cached bbox produced stale bounds';
                  END IF;
                END $$",
            )
            .unwrap();
        }

        #[pg_test]
        fn test_jenksbins_numerical_stability_and_nonnull_scalar_arrays() {
            for sql in [
                "SELECT ST_JenksBins(ARRAY[1000000001,1000000001,1000000002,1000000003,1000000010,1000000011,1000000012]::double precision[], 2) = ARRAY[1000000003,1000000012]::double precision[]",
                "SELECT ST_JenksBins(ARRAY[1e200,1e200,2e200,3e200,1e201,1.1e201,1.2e201]::double precision[], 2) = ARRAY[3e200,1.2e201]::double precision[]",
                "SELECT ST_JenksBins(ARRAY[1e-200,1e-200,2e-200,3e-200,1e-199,1.1e-199,1.2e-199]::double precision[], 2) = ARRAY[3e-200,1.2e-199]::double precision[]",
                "SELECT ST_JenksBins(v, 2) = ARRAY[1000000003,1000000012]::double precision[] FROM unnest(ARRAY[1000000001,1000000001,1000000002,1000000003,1000000010,1000000011,1000000012]::double precision[]) v",
                "SELECT ST_JenksBins(ARRAY[1,2,3,10,11,12]::double precision[], 1) = ARRAY[12]::double precision[]",
                "SELECT ST_JenksBins(ARRAY[1,2,3,10,11,12]::double precision[], 1, true) = ARRAY[1]::double precision[]",
                "SELECT ST_JenksBins(ARRAY[1,2,10,11]::real[], 2) = ARRAY[2,11]::double precision[]",
                "SELECT ST_JenksBins(ARRAY[1,2,10,11]::bigint[], 2) = ARRAY[2,11]::double precision[]",
                "SELECT ST_JenksBins(ARRAY[1,2,10,11]::integer[], 2) = ARRAY[2,11]::double precision[]",
                "SELECT ST_JenksBins(ARRAY[1,2,10,11]::smallint[], 2) = ARRAY[2,11]::double precision[]",
            ] {
                assert_eq!(Spi::get_one::<bool>(sql).unwrap(), Some(true), "{sql}");
            }
        }

        #[pg_test(error = "breaks must not be NULL")]
        fn test_jenksbins_aggregate_rejects_null_breaks() {
            Spi::run("SELECT ST_JenksBins(1.0::double precision, NULL::integer)").unwrap();
        }

        #[pg_test(error = "ST_JenksBins invert argument must not be NULL")]
        fn test_jenksbins_aggregate_rejects_null_invert() {
            Spi::run("SELECT ST_JenksBins(1.0::double precision, 2, NULL::boolean)").unwrap();
        }

        #[pg_test(error = "ST_EvilTransform requires a PostGIS geometry")]
        fn test_rejects_zero_scalar_before_pointer_access() {
            Spi::run("SELECT ST_EvilTransform(0, 990001)").unwrap();
        }

        #[pg_test]
        fn test_jenksbins_outlier_cancellation_and_window_aggregate() {
            for sql in [
                "SELECT ST_JenksBins(ARRAY[1,2,3,100,101,102,1e300]::double precision[], 3) = ARRAY[3,102,1e300]::double precision[]",
                "SELECT ST_JenksBins(v, 4, true) = ARRAY[-1e300,1,100,1e300]::double precision[] FROM unnest(ARRAY[-1e300,1,2,3,100,101,102,1e300]::double precision[]) v",
                "SELECT ST_JenksBins(ARRAY[0.0, 1000000001.0, 1000000002.0, 1000000003.0, 1000000010.0, 1000000011.0, 1000000012.0]::double precision[], 3) = ARRAY[0.0, 1000000003.0, 1000000012.0]::double precision[]",
                "SELECT ST_JenksBins(ARRAY[-1000000000.0, 0.0, 1.0, 2.0, 10.0, 11.0, 12.0, 1000000000.0]::double precision[], 4) = ARRAY[-1000000000.0, 2.0, 12.0, 1000000000.0]::double precision[]",
                "SELECT ST_JenksBins(v, 3) = ARRAY[0.0, 1000000003.0, 1000000012.0]::double precision[] FROM unnest(ARRAY[0.0, 1000000001.0, 1000000002.0, 1000000003.0, 1000000010.0, 1000000011.0, 1000000012.0]::double precision[]) v",
                "WITH w AS (
                   SELECT id, ST_JenksBins(v, 2) OVER (ORDER BY id) AS bins
                   FROM (VALUES (1, 1.0::double precision), (2, 2.0), (3, 10.0), (4, 11.0)) AS t(id, v)
                 )
                 SELECT bool_and(
                   CASE id
                     WHEN 1 THEN bins = ARRAY[1.0]::double precision[]
                     WHEN 2 THEN bins = ARRAY[1.0, 2.0]::double precision[]
                     WHEN 3 THEN bins = ARRAY[2.0, 10.0]::double precision[]
                     WHEN 4 THEN bins = ARRAY[2.0, 11.0]::double precision[]
                   END
                 ) FROM w",
            ] {
                assert_eq!(Spi::get_one::<bool>(sql).unwrap(), Some(true), "{sql}");
            }
        }

        #[pg_test]
        fn test_from_proj_custom_alias_relabeling_without_setsrid() {
            for sql in [
                "SELECT ST_SRID(g) = 4326 AND abs(ST_X(g) - ST_X(ST_EvilTransform(ST_SetSRID('POINT(120 30)'::geometry, 990001), 4326))) < 1e-12 FROM (SELECT ST_EvilTransform('SRID=3857;POINT(120 30)'::geometry, 'GCJ02', 4326) AS g) t",
                "SELECT ST_SRID(g) = 990002 AND ST_AsEWKB(g) = ST_AsEWKB(ST_EvilTransform(ST_SetSRID('POINT(120 30)'::geometry, 990001), 990002)) FROM (SELECT ST_EvilTransform('SRID=3857;POINT(120 30)'::geometry, 'GCJ02', 'BD09') AS g) t",
                "SELECT ST_SRID(g) = 3857 AND ST_AsEWKB(g) = ST_AsEWKB(ST_EvilTransform(ST_SetSRID('POINT(120 30)'::geometry, 990002), 3857)) FROM (SELECT ST_EvilTransform('SRID=0;POINT(120 30)'::geometry, 'BD09', 3857) AS g) t",
                "SELECT ST_SRID(g) = 0 AND abs(ST_X(g) - ST_X(ST_EvilTransform(ST_SetSRID('POINT(120 30)'::geometry, 990001), 4326))) < 1e-12 FROM (SELECT ST_EvilTransform('SRID=3857;POINT(120 30)'::geometry, 'GCJ02', '+proj=longlat +datum=WGS84 +no_defs') AS g) t",
                "SELECT ST_SRID(g) = 4490 AND ST_X(g) = 120 AND ST_Y(g) = 30 FROM (SELECT ST_EvilTransform('SRID=3857;POINT(120 30)'::geometry, 'CGCS2000', 4490) AS g) t",
            ] {
                assert_eq!(Spi::get_one::<bool>(sql).unwrap(), Some(true), "{sql}");
            }
        }

        #[pg_test]
        fn test_ewkb_iso_zm_internal() {
            for wkt in [
                "POINT Z (120 30 7)",
                "POINT M (120 30 8)",
                "POINT ZM (120 30 7 8)",
                "LINESTRING ZM (120 30 7 8, 121 31 9 10)",
            ] {
                let sql = format!(
                    "WITH src AS (SELECT ST_GeomFromText('{wkt}', 4326) AS g),
                          iso AS (SELECT ST_GeomFromWKB(eviltransform_internal.__st_eviltransform_ewkb(ST_AsBinary(g), 1), 990001) AS out_g,
                                         ST_EvilTransform(g, 990001) AS direct_g
                                  FROM src)
                     SELECT ST_AsEWKB(out_g) = ST_AsEWKB(direct_g) FROM iso"
                );
                assert_eq!(Spi::get_one::<bool>(&sql).unwrap(), Some(true), "{wkt}");
            }
        }

        #[pg_test]
        fn test_nurbscurve_transform_and_bbox() {
            let has_nurbs = Spi::get_one::<bool>(
                "SELECT EXISTS (SELECT 1 FROM pg_proc WHERE proname = 'st_makenurbscurve')",
            )
            .unwrap()
            .unwrap_or(false);
            if !has_nurbs {
                return;
            }
            Spi::run(
                "DO $$
                DECLARE src geometry; out_g geometry; back_g geometry; line_g geometry; pt record;
                BEGIN
                  FOR src IN
                    SELECT g FROM (VALUES
                      (ST_SetSRID(ST_MakeNURBSCurve(2, ST_GeomFromText('LINESTRING(120 30, 120.5 30.5, 121 30)')), 4326)),
                      (PostGIS_AddBBox(ST_SetSRID(ST_MakeNURBSCurve(2, ST_GeomFromText('LINESTRING(120 30, 120.5 30.5, 121 30)')), 4326))),
                      (PostGIS_AddBBox(ST_SetSRID(ST_MakeNURBSCurve(2, ST_GeomFromText('LINESTRING Z (120 30 5, 120.5 30.5 6, 121 30 7)'), ARRAY[1.0, 2.0, 1.0]), 4326))),
                      (ST_SetSRID('NURBSCURVE EMPTY'::geometry, 4326))
                    ) AS v(g)
                  LOOP
                    out_g := ST_EvilTransform(src, 990001);
                    IF ST_GeometryType(out_g) <> ST_GeometryType(src)
                       OR ST_SRID(out_g) <> 990001
                       OR ST_IsEmpty(out_g) <> ST_IsEmpty(src)
                       OR ST_NPoints(out_g) <> ST_NPoints(src)
                       OR ST_NURBSCurveIsRational(out_g) <> ST_NURBSCurveIsRational(src) THEN
                      RAISE EXCEPTION 'NURBSCURVE structure changed';
                    END IF;
                    IF NOT ST_IsEmpty(src) THEN
                      line_g := ST_NURBSToLineString(out_g, 8);
                      FOR pt IN SELECT geom FROM ST_DumpPoints(line_g) LOOP
                        IF NOT (out_g && pt.geom) THEN
                          RAISE EXCEPTION 'NURBSCURVE cached bbox does not cover curve';
                        END IF;
                      END LOOP;
                      IF ST_HasZ(src) AND (ST_ZMin(src::box3d) IS DISTINCT FROM ST_ZMin(out_g::box3d)
                                           OR ST_ZMax(src::box3d) IS DISTINCT FROM ST_ZMax(out_g::box3d)) THEN
                        RAISE EXCEPTION 'NURBSCURVE Z bounds changed';
                      END IF;
                      back_g := ST_GeomFromEWKB(eviltransform_internal.__st_eviltransform_ewkb(ST_AsEWKB(src), 1));
                      IF ST_AsEWKB(ST_SetSRID(back_g, 990001)) <> ST_AsEWKB(out_g) THEN
                        RAISE EXCEPTION 'NURBSCURVE EWKB mismatch';
                      END IF;
                    END IF;
                  END LOOP;
                END $$",
            )
            .unwrap();
        }

        #[pg_test]
        fn test_solid_extended_flag_transform() {
            let has_sfcgal = Spi::get_one::<bool>(
                "SELECT EXISTS (SELECT 1 FROM pg_available_extensions WHERE name = 'postgis_sfcgal')",
            )
            .unwrap()
            .unwrap_or(false);
            if !has_sfcgal {
                return;
            }
            Spi::run("CREATE EXTENSION IF NOT EXISTS postgis_sfcgal").unwrap();
            Spi::run(
                "DO $$
                DECLARE solid geometry; out_g geometry;
                BEGIN
                  solid := ST_SetSRID(ST_MakeSolid(
                    'POLYHEDRALSURFACE Z (
                      ((120 30 0, 120 31 0, 121 31 0, 121 30 0, 120 30 0)),
                      ((120 30 1, 121 30 1, 121 31 1, 120 31 1, 120 30 1)),
                      ((120 30 0, 121 30 0, 121 30 1, 120 30 1, 120 30 0)),
                      ((121 30 0, 121 31 0, 121 31 1, 121 30 1, 121 30 0)),
                      ((121 31 0, 120 31 0, 120 31 1, 121 31 1, 121 31 0)),
                      ((120 31 0, 120 30 0, 120 30 1, 120 31 1, 120 31 0))
                    )'::geometry), 4326);
                  out_g := ST_EvilTransform(solid, 990001);
                  IF ST_SRID(out_g) <> 990001
                     OR NOT ST_IsSolid(out_g)
                     OR ST_NPoints(out_g) <> ST_NPoints(solid)
                     OR NOT (out_g && ST_PointN(ST_ExteriorRing(ST_GeometryN(out_g, 1)), 1)) THEN
                    RAISE EXCEPTION 'solid extended-flag geometry transform failed';
                  END IF;
                END $$",
            )
            .unwrap();
        }

        #[pg_test]
        fn test_china_border_and_overseas_no_op() {
            Spi::run(
                "DO $$
                DECLARE
                  g geometry;
                  out_gcj geometry;
                  out_bd geometry;
                  back_gcj geometry;
                  back_bd geometry;
                  line_in geometry;
                  line_out geometry;
                  r record;
                BEGIN
                  -- Neighboring countries and overseas points inside the legacy single bbox stay exact WGS-84.
                  FOR r IN
                    SELECT * FROM (VALUES
                      ('Seoul', 126.9780, 37.5665),
                      ('Tokyo', 139.6503, 35.6762),
                      ('Yonaguni', 122.9920, 24.4680),
                      ('Basco', 121.9702, 20.4487),
                      ('Vladivostok', 131.8855, 43.1155),
                      ('Khabarovsk', 135.0719, 48.4802),
                      ('Ulaanbaatar', 106.9057, 47.8864),
                      ('Kathmandu', 85.3240, 27.7172),
                      ('Hanoi', 105.8342, 21.0278),
                      ('Manila', 120.9842, 14.5995),
                      ('Singapore', 103.8198, 1.3521)
                    ) AS v(name, lng, lat)
                  LOOP
                    g := ST_SetSRID(ST_MakePoint(r.lng, r.lat), 4326);
                    out_gcj := ST_EvilTransform(g, 990001);
                    out_bd := ST_EvilTransform(g, 990002);
                    IF ST_SRID(out_gcj) <> 990001 OR ST_X(out_gcj) <> r.lng OR ST_Y(out_gcj) <> r.lat THEN
                      RAISE EXCEPTION '% unexpectedly shifted by 4326->990001', r.name;
                    END IF;
                    IF ST_SRID(out_bd) <> 990002 OR ST_X(out_bd) <> r.lng OR ST_Y(out_bd) <> r.lat THEN
                      RAISE EXCEPTION '% unexpectedly shifted by 4326->990002', r.name;
                    END IF;
                    IF ST_X(ST_EvilTransform(out_gcj, 990002)) <> r.lng
                       OR ST_Y(ST_EvilTransform(out_gcj, 990002)) <> r.lat THEN
                      RAISE EXCEPTION '% unexpectedly shifted by 990001->990002', r.name;
                    END IF;
                  END LOOP;

                  -- Mainland China, Hong Kong, Macau, and Taiwan points transform and round-trip cleanly.
                  FOR r IN
                    SELECT * FROM (VALUES
                      ('Heihe', 127.5280, 50.2450),
                      ('Dongji', 135.0400, 48.3740),
                      ('Wusuli', 123.2620, 53.5580),
                      ('Simuhana', 73.9200, 39.6980),
                      ('Sanya', 109.5120, 18.2528),
                      ('HongKong', 114.1589, 22.2819),
                      ('Macau', 113.5439, 22.1987),
                      ('HZMB', 113.7800, 22.2830),
                      ('Taipei', 121.5654, 25.0330),
                      ('Kaohsiung', 120.3014, 22.6273),
                      ('Kinmen', 118.3760, 24.4490),
                      ('Matsu', 119.9360, 26.1580)
                    ) AS v(name, lng, lat)
                  LOOP
                    g := ST_SetSRID(ST_MakePoint(r.lng, r.lat), 4326);
                    out_gcj := ST_EvilTransform(g, 990001);
                    out_bd := ST_EvilTransform(g, 990002);
                    back_gcj := ST_EvilTransform(out_gcj, 4326);
                    back_bd := ST_EvilTransform(out_bd, 4326);
                    IF ST_X(out_gcj) = r.lng AND ST_Y(out_gcj) = r.lat THEN
                      RAISE EXCEPTION '% was not shifted by 4326->990001', r.name;
                    END IF;
                    IF abs(ST_X(out_bd) - ST_X(out_gcj)) < 1e-3 OR abs(ST_Y(out_bd) - ST_Y(out_gcj)) < 1e-3 THEN
                      RAISE EXCEPTION '% missing BD-09 offset', r.name;
                    END IF;
                    IF abs(ST_X(back_gcj) - r.lng) > 1e-4 OR abs(ST_Y(back_gcj) - r.lat) > 1e-4 THEN
                      RAISE EXCEPTION '% failed GCJ round-trip', r.name;
                    END IF;
                    IF abs(ST_X(back_bd) - r.lng) > 1e-4 OR abs(ST_Y(back_bd) - r.lat) > 1e-4 THEN
                      RAISE EXCEPTION '% failed BD round-trip', r.name;
                    END IF;
                  END LOOP;

                  -- LineString straddling Taiwan and Yonaguni (Japan) transforms only the inside vertex.
                  line_in := ST_GeomFromText('LINESTRING(121.5654 25.0330, 122.9920 24.4680)', 4326);
                  line_out := ST_EvilTransform(line_in, 990002);
                  IF ST_X(ST_PointN(line_out, 1)) = 121.5654
                     OR ST_X(ST_PointN(line_out, 2)) <> 122.9920
                     OR ST_Y(ST_PointN(line_out, 2)) <> 24.4680 THEN
                    RAISE EXCEPTION 'straddling linestring did not preserve outside vertex';
                  END IF;
                END $$",
            )
            .unwrap();
        }
    }
}
