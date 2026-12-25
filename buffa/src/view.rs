//! Zero-copy borrowed message views.
//!
//! Buffa generates two representations for each protobuf message:
//!
//! - **Owned** (`MyMessage`): uses `String`, `Vec<u8>`, `Vec<T>` for fields.
//!   Suitable for building messages, long-lived storage, and mutation.
//!
//! - **Borrowed** (`MyMessageView<'a>`): uses `&'a str`, `&'a [u8]`, and
//!   slice-backed repeated fields. Borrows directly from the input buffer
//!   for zero-copy deserialization on the read path.
//!
//! # Motivation
//!
//! In a typical RPC handler, the request is parsed from a buffer, fields are
//! read, and the buffer is discarded. With owned types, every string and bytes
//! field requires an allocation + copy. With view types, strings and bytes
//! borrow directly from the input buffer — no allocation at all.
//!
//! This is analogous to how Cap'n Proto's Rust implementation works, and how
//! Go achieves zero-copy string deserialization via its garbage collector.
//!
//! # Usage pattern
//!
//! ```rust,ignore
//! // Decode a view (zero-copy, borrows from `wire_bytes`)
//! let request = MyRequestView::decode_view(&wire_bytes)?;
//! println!("name: {}", request.name);  // &str, no allocation
//!
//! // Build an owned response
//! let response = MyResponse {
//!     id: request.id,
//!     status: "ok".into(),
//!     ..Default::default()
//! };
//!
//! // Convert view to owned if needed for storage
//! let owned: MyRequest = request.to_owned_message()?;
//! ```
//!
//! # Reborrowing from `OwnedView`
//!
//! [`OwnedView<V>`](OwnedView) wraps a decoded view with the lifetime erased
//! to `'static`. The inner view is reached through
//! [`OwnedView::reborrow`], which ties the borrow to the `OwnedView` itself —
//! field reads, assigning the view to a binding, passing it to a function
//! with a non-`'static` lifetime parameter, and returning a borrowed field
//! all go through the same call:
//!
//! ```no_run
//! # use buffa::view::OwnedView;
//! # use buffa::__doctest_fixtures::PersonView;
//! // reborrow ties the returned borrow to the OwnedView's lifetime.
//! fn handler<'a>(req: &'a OwnedView<PersonView<'static>>) -> &'a str {
//!     req.reborrow().name
//! }
//! ```
//!
//! The view is deliberately not exposed as `&V` (e.g. via `Deref`): `V` is
//! `FooView<'static>`, so its borrowed fields would *appear* `'static` to the
//! compiler and could outlive the buffer they point into. `reborrow` narrows
//! that synthetic `'static` down to the `OwnedView`'s real lifetime. Generated
//! code also provides a per-message `FooOwnedView` wrapper with field accessor
//! methods, so handler code rarely needs to call `reborrow` directly. See
//! [`OwnedView`] for details.
//!
//! The same synthetic `'static` is what `V::decode_view` sees, so every
//! `OwnedView` constructor requires `V: `[`ViewLifetimeParametric`] — the
//! `unsafe` marker asserting that no impl on `V` can let a borrow of that
//! buffer outlive the view. Codegen emits it for every generated view;
//! hand-written views opt in with an explicit `unsafe impl`.
//!
//! # Generated code shape
//!
//! For a message like:
//! ```protobuf
//! message Person {
//!   string name = 1;
//!   int32 id = 2;
//!   bytes avatar = 3;
//!   repeated string tags = 4;
//!   Address address = 5;
//! }
//! ```
//!
//! Buffa generates:
//! ```rust,ignore
//! // Owned type (heap-allocated strings and vecs)
//! pub struct Person {
//!     pub name: String,
//!     pub id: i32,
//!     pub avatar: Vec<u8>,
//!     pub tags: Vec<String>,
//!     pub address: MessageField<Address>,
//!     #[doc(hidden)] pub __buffa_unknown_fields: UnknownFields,
//! }
//!
//! // Borrowed view type (zero-copy from input buffer)
//! pub struct PersonView<'a> {
//!     pub name: &'a str,
//!     pub id: i32,
//!     pub avatar: &'a [u8],
//!     pub tags: RepeatedView<'a, &'a str>,
//!     pub address: MessageFieldView<AddressView<'a>>,
//!     pub __buffa_unknown_fields: UnknownFieldsView<'a>,
//! }
//! ```

use crate::encode_sink::EncodeSink;
use crate::error::DecodeError;
use crate::message::Message as _;
use bytes::Bytes;

/// Trait for zero-copy borrowed message views.
///
/// View types borrow from the input buffer and provide read-only access
/// to message fields without allocation. Each generated `MyMessageView<'a>`
/// implements this trait.
///
/// The lifetime `'a` ties the view to the input buffer — the view cannot
/// outlive the buffer it was decoded from.
///
/// A hand-written implementation that is to be used through [`OwnedView`]
/// must also implement [`ViewReborrow`] and the `unsafe` marker
/// [`ViewLifetimeParametric`], whose `# Safety` section states what the
/// implementation must guarantee.
///
/// Generated view structs may gain fields across releases; see the
/// [struct evolution policy on `Message`](crate::Message#struct-evolution-policy).
pub trait MessageView<'a>: Sized {
    /// The corresponding owned message type.
    type Owned: crate::Message;

    /// Decode a view from a buffer, borrowing string/bytes fields directly.
    ///
    /// The returned view borrows from `buf`'s underlying bytes. The caller
    /// must ensure the buffer is contiguous (e.g., `&[u8]` or `bytes::Bytes`).
    ///
    /// Decoding validates the whole message tree eagerly. For
    /// decode-on-access of large sub-message trees, see the opt-in
    /// [`LazyMessageView`] family (`lazy_views` codegen option).
    ///
    /// Generated impls construct a default [`DecodeContext`](crate::DecodeContext)
    /// and delegate to [`decode_view_ctx`](Self::decode_view_ctx). (Kept
    /// required, without a `Self: Default` bound, so generic callers stay
    /// bound-free.)
    ///
    /// The default context carries the same three budgets
    /// [`Message::decode`](crate::Message::decode) applies:
    /// [`RECURSION_LIMIT`](crate::RECURSION_LIMIT),
    /// [`DEFAULT_UNKNOWN_FIELD_LIMIT`](crate::DEFAULT_UNKNOWN_FIELD_LIMIT), and
    /// [`DEFAULT_ELEMENT_MEMORY_LIMIT`](crate::DEFAULT_ELEMENT_MEMORY_LIMIT).
    /// Repeated message, group, string, and bytes elements and map entries are
    /// charged, each at its size in the view or in the owned message, whichever
    /// is larger. So the budget also covers the owned elements that converting
    /// the view creates. Borrowed string and bytes contents are not charged.
    /// Repeated numeric and enum elements are not charged, whether packed or
    /// unpacked.
    ///
    /// This method does not enforce a maximum input size; use
    /// [`DecodeOptions::decode_view`](crate::DecodeOptions::decode_view) when
    /// an input-size cap is required.
    fn decode_view(buf: &'a [u8]) -> Result<Self, DecodeError>;

    /// Decode a view under custom decode limits.
    ///
    /// Used by [`DecodeOptions::decode_view`](crate::DecodeOptions::decode_view)
    /// to pass a non-default recursion depth, unknown-field allowance, and
    /// element-memory budget.
    /// The default implementation delegates to
    /// [`decode_view`](Self::decode_view) and **ignores the context** —
    /// a hand-written `MessageView` that recurses or preserves unknown
    /// fields must override this method to honor the limits configured on
    /// `DecodeOptions`. Implementing
    /// [`merge_view_field`](Self::merge_view_field) is **not sufficient**:
    /// without this override, `DecodeOptions` limits never reach your
    /// field arms. The one-line override is
    /// `Self::decode_view_ctx(buf, ctx)` (when `Self: Default`). Generated
    /// code always overrides it that way.
    ///
    /// Not to be confused with [`decode_view_ctx`](Self::decode_view_ctx),
    /// which is the provided decoder that *honors* the context; this method
    /// is the override point `DecodeOptions` calls.
    fn decode_view_with_ctx(
        buf: &'a [u8],
        _ctx: crate::DecodeContext<'_>,
    ) -> Result<Self, DecodeError> {
        Self::decode_view(buf)
    }

    /// Decode a view under an explicit [`DecodeContext`](crate::DecodeContext)
    /// (remaining recursion depth, unknown-field allowance, and element-memory
    /// budget), driving the provided tag loop over
    /// [`merge_view_field`](Self::merge_view_field).
    ///
    /// This is the bridge a hand-written impl uses to wire its required
    /// `decode_view` to its required `merge_view_field`:
    ///
    /// ```rust,ignore
    /// fn decode_view(buf: &'a [u8]) -> Result<Self, buffa::DecodeError> {
    ///     let limit = core::cell::Cell::new(buffa::DEFAULT_UNKNOWN_FIELD_LIMIT);
    ///     let elem = core::cell::Cell::new(buffa::DEFAULT_ELEMENT_MEMORY_LIMIT);
    ///     Self::decode_view_ctx(
    ///         buf,
    ///         buffa::DecodeContext::new(buffa::RECURSION_LIMIT, &limit)
    ///             .with_element_memory(&elem),
    ///     )
    /// }
    /// ```
    ///
    /// Attaching the element-memory budget is load-bearing, not decoration.
    /// [`register_element_memory`](crate::DecodeContext::register_element_memory)
    /// returns `Ok(())` when no budget is attached, so a context built without
    /// [`with_element_memory`](crate::DecodeContext::with_element_memory)
    /// turns every repeated-element charge in every field arm into a no-op.
    ///
    /// Also called by generated sub-message decode arms with a descended
    /// context. Not to be confused with
    /// [`decode_view_with_ctx`](Self::decode_view_with_ctx), the
    /// `DecodeOptions` override point whose *default* ignores the context.
    ///
    /// # Errors
    ///
    /// Returns a [`DecodeError`] on malformed input, a wire-type mismatch, or
    /// when a configured decode limit (recursion depth, unknown-field
    /// allowance, or element-memory budget) is exceeded.
    fn decode_view_ctx(buf: &'a [u8], ctx: crate::DecodeContext<'_>) -> Result<Self, DecodeError>
    where
        Self: Default,
    {
        let mut view = Self::default();
        view.merge_into_view(buf, ctx)?;
        Ok(view)
    }

    /// Merge fields from `buf` into this view (proto merge semantics):
    /// repeated fields append, singular fields last-wins, singular message
    /// fields merge recursively.
    ///
    /// The per-message work is the field `match` in
    /// [`merge_view_field`](Self::merge_view_field); this provided method
    /// owns the tag loop that every generated view previously restated.
    /// Each iteration consumes the field's tag itself, so the loop makes
    /// progress even if an arm consumes no payload bytes.
    ///
    /// # Errors
    ///
    /// Returns a [`DecodeError`] on malformed input, a wire-type mismatch, or
    /// when a configured decode limit (recursion depth, unknown-field
    /// allowance, or element-memory budget) is exceeded.
    fn merge_into_view(
        &mut self,
        buf: &'a [u8],
        ctx: crate::DecodeContext<'_>,
    ) -> Result<(), DecodeError> {
        let mut cur: &'a [u8] = buf;
        while !cur.is_empty() {
            // Captured so unknown fields can preserve their raw byte span
            // (`before_tag.len() - cur.len()` after the payload is consumed).
            let before_tag = cur;
            let tag = crate::encoding::Tag::decode(&mut cur)?;
            cur = self.merge_view_field(tag, cur, before_tag, ctx)?;
        }
        Ok(())
    }

    /// Decode one field's payload into this view (generated per message).
    ///
    /// `cur` is the input positioned just past `tag`; the implementation
    /// returns the remaining input after the field's payload. The
    /// pass-by-value/return shape (rather than `&mut &'a [u8]`) keeps each
    /// arm's `&mut` borrow of the slice local to that arm — sub-message
    /// arms can hand `cur` slices to recursive decode calls without
    /// fighting a long-lived outer `&mut` reborrow. `before_tag` is the
    /// input including the tag bytes, for raw-span unknown-field capture.
    ///
    /// Hand-written views must supply this (it is the one method the
    /// provided decode loop requires). A view that instead overrides both
    /// [`decode_view`](Self::decode_view) and
    /// [`decode_view_with_ctx`](Self::decode_view_with_ctx) to decode by hand
    /// never reaches the provided loop, so it can satisfy the trait with a
    /// one-line `Ok(cur)` stub. The canonical shape is a match on
    /// the field number and the wire type. Mark the method `#[inline]`: the provided loop
    /// calls it once per field across the crate boundary, so the hint lets the
    /// optimizer fold the match into that loop.
    ///
    /// ```rust,ignore
    /// #[inline]
    /// fn merge_view_field(
    ///     &mut self,
    ///     tag: buffa::encoding::Tag,
    ///     cur: &'a [u8],
    ///     _before_tag: &'a [u8],
    ///     ctx: buffa::DecodeContext<'_>,
    /// ) -> Result<&'a [u8], buffa::DecodeError> {
    ///     let mut cur = cur;
    ///     match (tag.field_number(), tag.wire_type()) {
    ///         (1, WireType::Varint) => self.id = buffa::types::decode_int32(&mut cur)?,
    ///         (2, WireType::LengthDelimited) => self.name = buffa::types::borrow_str(&mut cur)?,
    ///         _ => buffa::encoding::skip_unknown_field(tag, &mut cur, ctx)?,
    ///     }
    ///     Ok(cur)
    /// }
    /// ```
    ///
    /// Views that preserve unknown fields capture the raw span — tag
    /// included — via `before_tag` (the span length is measured *after* the
    /// payload is consumed) and store it with
    /// [`UnknownFieldsView::push_record`], which charges the context's
    /// unknown-field allowance per field (including fields nested in
    /// unknown groups) so that [`to_owned_message`](Self::to_owned_message)
    /// cannot exhaust it later; the provided loop stays message-agnostic:
    ///
    /// ```rust,ignore
    /// _ => {
    ///     buffa::encoding::skip_unknown_field(tag, &mut cur, ctx)?;
    ///     let span_len = before_tag.len().checked_sub(cur.len())
    ///         .ok_or(buffa::DecodeError::UnexpectedEof)?;
    ///     self.unknown_fields.push_record(before_tag, span_len, ctx)?;
    /// }
    /// ```
    ///
    /// The returned slice must be a suffix of `cur` (and hence of
    /// `before_tag`): the provided loop continues from it, and the
    /// unknown-field span is measured as `before_tag.len() - cur.len()`, which
    /// underflows and panics if the returned slice is longer than the input.
    ///
    /// # Errors
    ///
    /// Returns a [`DecodeError`] on malformed payloads, wire-type mismatches,
    /// or when a configured decode limit is exceeded.
    fn merge_view_field(
        &mut self,
        tag: crate::encoding::Tag,
        cur: &'a [u8],
        before_tag: &'a [u8],
        ctx: crate::DecodeContext<'_>,
    ) -> Result<&'a [u8], DecodeError>;

    /// Convert this view to the owned message type.
    ///
    /// This allocates and copies all borrowed fields. Equivalent to
    /// [`to_owned_from_source(None)`](Self::to_owned_from_source).
    ///
    /// For views produced by [`decode_view`](Self::decode_view) (or the
    /// other wire-decoding entry points), this cannot fail: decoding
    /// charged the unknown-field allowance with exactly the slots that
    /// re-materializing preserved unknown fields consumes, every span was
    /// parsed off the wire, and re-materialization replays under the field
    /// budget and group-nesting depth recorded at decode time. The `Result`
    /// remains for hand-written view impls and for views holding manually
    /// pushed ([`UnknownFieldsView::push_raw`]) unknown-field spans.
    /// [`OwnedView`], which always holds a wire-decoded view, exposes this
    /// conversion infallibly — see
    /// [`OwnedView::to_owned_message`](OwnedView::to_owned_message) (and the
    /// generated `FooOwnedView` wrappers likewise).
    ///
    /// # Errors
    ///
    /// Returns an error if re-materializing preserved unknown fields fails —
    /// possible only for views not produced by wire decoding, as described
    /// above.
    fn to_owned_message(&self) -> Result<Self::Owned, DecodeError>;

    /// Convert this view to the owned message type, optionally slicing
    /// `bytes::Bytes`-typed fields from `source` instead of copying.
    ///
    /// When `source` is the [`Bytes`] buffer this view was decoded from,
    /// owned fields configured for `bytes::Bytes` (via the `bytes_fields`
    /// codegen option) are produced via [`Bytes::slice_ref`] — a refcount
    /// bump, no allocation or copy. Borrowed fields that fall outside
    /// `source` (e.g. on a manually-constructed view) and the `None` case
    /// fall back to [`Bytes::copy_from_slice`].
    ///
    /// Generated view types override this; the default delegates to
    /// [`to_owned_message`](Self::to_owned_message) so hand-written impls
    /// need only provide that method.
    ///
    /// # Errors
    ///
    /// Same contract as [`to_owned_message`](Self::to_owned_message).
    fn to_owned_from_source(&self, source: Option<&Bytes>) -> Result<Self::Owned, DecodeError> {
        let _ = source;
        self.to_owned_message()
    }
}

/// Exposes the real lifetime of an [`OwnedView`]'s borrows.
///
/// `OwnedView<V>` stores `V` with a `'static` lifetime — the actual borrows
/// point into its internal [`Bytes`] buffer. `ViewReborrow` lets
/// [`OwnedView::reborrow`] return a reference typed as `&'b V::Reborrowed<'b>`,
/// tying the borrow to `&'b self` so the compiler can reason about it correctly.
///
/// Codegen emits `impl ViewReborrow` automatically for every generated view
/// type. A hand-written view type used through [`OwnedView`] must provide
/// it — it is a supertrait of [`ViewLifetimeParametric`], which every
/// `OwnedView` constructor requires — alongside that `unsafe` marker.
///
/// # Soundness
///
/// `ViewReborrow` is a **safe** trait. Soundness is established mechanically
/// by the compiler at each impl site: the [`reborrow`](Self::reborrow) method
/// body coerces a `&'b Self` (where `Self = FooView<'static>`) to
/// `&'b Self::Reborrowed<'b>` (= `&'b FooView<'b>`). Rust accepts this only
/// when `FooView` is **covariant** in its lifetime parameter — a covariant
/// `FooView<'static>` is a subtype of `FooView<'b>` and the coercion is a
/// standard subtyping move. Invariant fields (`Cell<&'a T>`, `&'a mut T`,
/// `fn(&'a T)`) make the type invariant in `'a`; the trait body then fails
/// to compile and the impl is rejected — which is exactly what should
/// happen, because narrowing the lifetime of an invariant view *would* be
/// unsound.
///
/// Hand-written impls cannot accidentally introduce undefined behaviour
/// without writing `unsafe` themselves: the canonical body is just `this`,
/// which the type checker accepts iff the variance permits the coercion.
#[rustversion::attr(
    since(1.78),
    diagnostic::on_unimplemented(
        message = "`{Self}` does not implement `ViewReborrow` — required by `OwnedView::reborrow`",
        note = "for a generated view type, this impl is emitted automatically by codegen",
        note = "for a hand-written view type `MyView<'a>`, add:\n    impl ViewReborrow for MyView<'static> {{\n        type Reborrowed<'b> = MyView<'b>;\n        fn reborrow<'b>(this: &'b Self) -> &'b Self::Reborrowed<'b> {{ this }}\n    }}",
        note = "your `MessageView` impl must be parametric over the lifetime — `impl<'a> MessageView<'a> for MyView<'a>` — so that both `Self: MessageView<'static>` and `Reborrowed<'b>: MessageView<'b>` hold",
        note = "`MyView` must be covariant in its lifetime — fields like `&'a T` and `MessageFieldView<...>` are covariant; `Cell<&'a T>` and `&'a mut T` are not, and the trait body `{{ this }}` will fail to compile for invariant types"
    )
)]
pub trait ViewReborrow: MessageView<'static> {
    /// The same view type with its lifetime shortened to `'b`.
    ///
    /// The `Debug` bound is what lets `OwnedView<V>: Debug` hold for every
    /// `V: ViewReborrow` — generic code needs no `for<'b>` clause of its
    /// own. Every generated view implements `Debug`.
    type Reborrowed<'b>: MessageView<'b, Owned = <Self as MessageView<'static>>::Owned>
        + core::fmt::Debug
    where
        Self: 'b;

    /// Coerce `&'b Self` (= `&'b FooView<'static>`) to
    /// `&'b Self::Reborrowed<'b>` (= `&'b FooView<'b>`). The canonical body
    /// is just `this`; the compiler accepts it via standard lifetime
    /// variance for covariant view types.
    ///
    /// Called by [`OwnedView::reborrow`]; users shouldn't need to call this
    /// method directly.
    fn reborrow<'b>(this: &'b Self) -> &'b Self::Reborrowed<'b>;
}

/// Implement [`ViewReborrow`] for a generated view type.
///
/// Emitted by generated code (one invocation per view struct); the trait's
/// `on_unimplemented` note shows the equivalent expansion for hand-written
/// views. A view used through [`OwnedView`] also needs the `unsafe` marker
/// [`ViewLifetimeParametric`] — see
/// [`unsafe_impl_view_lifetime_parametric!`](macro@crate::unsafe_impl_view_lifetime_parametric).
///
/// ```rust,ignore
/// buffa::impl_view_reborrow!(MyMessageView);
/// ```
#[macro_export]
macro_rules! impl_view_reborrow {
    ($ty:ident) => {
        impl $crate::ViewReborrow for $ty<'static> {
            type Reborrowed<'b> = $ty<'b>;
            fn reborrow<'b>(this: &'b Self) -> &'b Self::Reborrowed<'b> {
                this
            }
        }
    };
}

/// Marker asserting that a view type is parametric in its buffer lifetime —
/// the soundness contract behind [`OwnedView`].
///
/// `OwnedView<V>` hands `V::decode_view` a slice whose lifetime has been
/// forged to `'static` while the bytes really live only as long as the
/// `OwnedView`'s [`Bytes`]. That is sound only if nothing `V` does can let
/// a borrow of that slice outlive the `V` value itself. Every generated
/// `FooView<'a>` has this property structurally: the struct is generic
/// over `'a` and every impl is parametric in it, so no impl can tell
/// `'static` apart from any other lifetime, and none has a way to stash a
/// field borrow anywhere that outlives `Self` without writing `unsafe`.
///
/// A hand-written `impl MessageView<'static> for MyView` has no such
/// guarantee: inside `decode_view`, or inside any impl on the view that
/// `OwnedView` invokes, it can copy a `&'static str` borrowed from the
/// buffer into a `static`, and the copy dangles once the `OwnedView` drops
/// — a use-after-free reachable from safe code. Every [`OwnedView`]
/// constructor therefore requires `V: ViewLifetimeParametric`, so the forged
/// `'static` slice never reaches a view that has not made this assertion
/// with an explicit `unsafe impl`.
///
/// Codegen emits the impl for every generated view through
/// [`unsafe_impl_view_lifetime_parametric!`](macro@crate::unsafe_impl_view_lifetime_parametric).
/// [`ViewReborrow`] is a supertrait:
/// it is the mechanical witness that the view is covariant in its lifetime,
/// and it lets `OwnedView` route its own `Debug`, `PartialEq`, `Serialize`
/// and [`to_owned_message`](OwnedView::to_owned_message) through a
/// [`reborrow`](ViewReborrow::reborrow)ed `V::Reborrowed<'_>` rather than
/// the `'static`-typed view (`Clone` is the one impl that must run on `V`
/// itself, since it has to produce another `V`).
///
/// # Safety
///
/// Implementors assert that no borrow derived from the `&'static [u8]`
/// passed to [`MessageView::decode_view`] or
/// [`decode_view_with_ctx`](MessageView::decode_view_with_ctx) — including
/// every borrow held in a field of `Self` — can outlive the `Self` value it
/// was decoded into, nor be exposed at a lifetime longer than a borrow of
/// that value. Two obligations follow, and they apply to every impl on
/// `Self` (the lists are illustrative, not exhaustive):
///
/// - No impl may copy such a borrow into storage that outlives `Self` — a
///   `static`, a thread-local, a leaked `Box`, a channel, a longer-lived
///   struct. That covers the [`MessageView<'static>`](MessageView) impl
///   (`decode_view`, `decode_view_with_ctx`, `decode_view_ctx`,
///   `merge_into_view`, `merge_view_field`, `to_owned_message`,
///   `to_owned_from_source`), `Self`'s `Drop`, `Clone`, `Debug`,
///   `PartialEq`/`Eq`, `Hash` and (`json` feature) `serde::Serialize`
///   impls, and anything reachable from those, such as the `Debug` impl of
///   a field type.
/// - The [`ViewReborrow`] impl must actually shorten the lifetime:
///   `Reborrowed<'b>` must be `Self` with its buffer lifetime replaced by
///   `'b`, exposing no buffer borrow longer than `'b`. (A `MessageView`
///   impl that is generic over a *second* lifetime can satisfy the GAT's
///   `MessageView<'b>` bound with `Reborrowed<'b> = Self`, which would let
///   [`OwnedView::reborrow`] hand out `'static` borrows.)
///
/// After `OwnedView`'s reborrow routing, three impls on `V` observe the
/// forged `'static`: the `MessageView<'static>` decode entry points
/// (`decode_view` / `decode_view_with_ctx` and what they call), `Clone`, and
/// [`ViewReborrow::reborrow`] itself, which receives `&'b MyView<'static>`
/// before shortening it. `Debug`, `PartialEq`, `Serialize` and
/// `to_owned_message` run on `Reborrowed<'b>` at the real lifetime; a
/// lifetime-generic view's `Drop` cannot be specialised to `'static` (Rust
/// requires a `Drop` impl to be as generic as the type), so it is parametric
/// by construction; and `MessageView::Owned` is `'static` (`Message:
/// DefaultInstance: 'static`), so `to_owned_message` cannot smuggle a borrow
/// out through the owned type. An audit of a hand-written view therefore
/// reduces to: is `decode_view*` parametric (written for `impl<'a>
/// MessageView<'a>`), is `Clone` derived or parametric, and is `reborrow` the
/// canonical [`impl_view_reborrow!`] body (`{ this }`), which retains nothing?
///
/// The trait is implemented for the `'static` instantiation
/// (`MyView<'static>`) because that is the type `OwnedView` stores, but the
/// assertion is about the type constructor `MyView<'_>` and every impl on
/// it. Prior art: `yoke::Yokeable` is an `unsafe` trait carrying the same
/// covariance-and-no-capture obligation for the same reason.
///
/// The simplest way to satisfy this is the way generated code does: make
/// the view struct generic over the buffer lifetime (`MyView<'a>`), every
/// impl other than `ViewReborrow` parametric in it
/// (`impl<'a> MessageView<'a> for MyView<'a>`,
/// `impl<'a> Debug for MyView<'a>`, …), and `ViewReborrow` the canonical
/// [`impl_view_reborrow!`] shape. Parametric code cannot observe that
/// `'a = 'static`, so the borrow checker itself prevents it from smuggling
/// a borrow past `Self`'s lifetime. An impl written only for `'static`
/// (`impl MessageView<'static> for MyView`) may be marked only if the view
/// holds no borrows from the buffer at all.
///
/// # Example
///
/// A parametric hand-written view opts in with an `unsafe impl` (the
/// `SAFETY` comment is the argument above):
///
/// ```rust,ignore
/// // SAFETY: `MyView<'a>` is generic over `'a`; every impl on it other than
/// // the canonical `impl_view_reborrow!` is parametric in `'a`, so no impl can
/// // retain a buffer borrow past `Self`.
/// unsafe impl buffa::ViewLifetimeParametric for MyView<'static> {}
/// ```
///
/// A non-parametric view is rejected at the [`OwnedView::decode`] call
/// site, so the forged `'static` slice never reaches its `decode_view`:
///
/// ```compile_fail,E0277
/// use buffa::{DecodeContext, DecodeError, MessageView, OwnedView};
/// use buffa::encoding::Tag;
/// # use buffa::__doctest_fixtures::Person;
///
/// struct Capturing {
///     name: &'static str,
/// }
///
/// impl MessageView<'static> for Capturing {
///     type Owned = Person;
///     fn decode_view(buf: &'static [u8]) -> Result<Self, DecodeError> {
///         // Sees the forged `'static` and could stash `name` anywhere.
///         Ok(Self { name: core::str::from_utf8(buf).unwrap_or("") })
///     }
///     fn merge_view_field(
///         &mut self,
///         _tag: Tag,
///         cur: &'static [u8],
///         _before_tag: &'static [u8],
///         _ctx: DecodeContext<'_>,
///     ) -> Result<&'static [u8], DecodeError> {
///         Ok(cur)
///     }
///     fn to_owned_message(&self) -> Result<Person, DecodeError> {
///         Ok(Person::default())
///     }
/// }
///
/// // error[E0277]: `Capturing` does not implement `ViewLifetimeParametric` —
/// //               required by every `OwnedView` constructor
/// let _ = OwnedView::<Capturing>::decode(buffa::bytes::Bytes::new());
/// ```
#[rustversion::attr(
    since(1.78),
    diagnostic::on_unimplemented(
        message = "`{Self}` does not implement `ViewLifetimeParametric` — required by every `OwnedView` constructor",
        note = "for a generated view type, this impl is emitted by codegen since buffa 0.10: \
                regenerate the crate that defines `{Self}` with buffa 0.10.0 or newer",
        note = "in code generic over `M: HasMessageView`, add the bound `M::View<'static>: ViewLifetimeParametric` \
                at the use site — it cannot live on the trait itself",
        note = "for a hand-written view type, audit it against the trait's `# Safety` section, then add \
                `unsafe impl buffa::ViewLifetimeParametric for MyView<'static> {{}}` (or \
                `buffa::unsafe_impl_view_lifetime_parametric!(MyView)`) with a `// SAFETY:` comment stating why \
                no impl on the view can retain a buffer borrow past the view"
    )
)]
pub unsafe trait ViewLifetimeParametric: ViewReborrow {}

/// Implement [`ViewLifetimeParametric`] for a view type.
///
/// Emitted by generated code (one invocation per view struct, next to
/// [`impl_view_reborrow!`]). It expands to
/// `unsafe impl ViewLifetimeParametric for $ty<'static> {}`; because the
/// `unsafe` token originates in this crate's macro rather than in the
/// consumer's source, the expansion is accepted under
/// `#![forbid(unsafe_code)]`, which generated code is routinely `include!`d
/// into.
///
/// # Safety
///
/// Invoking this macro asserts the [`ViewLifetimeParametric`] contract for
/// `$ty<'static>` exactly as a hand-written `unsafe impl` would: no impl on
/// `$ty` may retain a borrow of the decode buffer past the view. Codegen
/// discharges it structurally — every impl it emits other than the
/// canonical [`impl_view_reborrow!`] is parametric in the view's lifetime,
/// and any hand-written view nested as a field is only ever driven through
/// those parametric impls. A hand-written view type
/// must be audited against the trait's `# Safety` section before invoking
/// it, and should carry a `// SAFETY:` comment stating why it holds.
///
/// ```rust,ignore
/// // SAFETY: `MyMessageView<'a>` is generic over `'a` and every impl on it
/// // is parametric, so no impl can retain a buffer borrow past `Self`.
/// buffa::unsafe_impl_view_lifetime_parametric!(MyMessageView);
/// ```
#[macro_export]
macro_rules! unsafe_impl_view_lifetime_parametric {
    (:: $($seg:ident)::+) => {
        unsafe impl $crate::ViewLifetimeParametric for :: $($seg)::+<'static> {}
    };
    ($($seg:ident)::+) => {
        unsafe impl $crate::ViewLifetimeParametric for $($seg)::+<'static> {}
    };
}

/// Links an owned message type to its generated zero-copy view types.
///
/// For a message `Foo`, generated code implements this trait as
/// `View<'a> = FooView<'a>` (the borrowed view) and
/// `ViewHandle = FooOwnedView` (the self-contained `'static` handle). The
/// trait lets code that is generic over an owned message name those types —
/// for example an RPC framework that decodes `M::View<'_>` from a request
/// body it owns, or holds `M::ViewHandle` items in a stream — without
/// per-message glue on the consumer's side.
///
/// The associated types intentionally carry only structural bounds:
///
/// - [`View<'a>`](Self::View) is the message's view, with
///   [`Owned`](MessageView::Owned)` = Self`.
/// - [`ViewHandle`](Self::ViewHandle) is convertible from, and exposes via
///   [`AsRef`], the corresponding `OwnedView<Self::View<'static>>`, so
///   generic code can reach [`reborrow`](OwnedView::reborrow),
///   [`bytes`](OwnedView::bytes), and
///   [`to_owned_message`](OwnedView::to_owned_message) without naming the
///   concrete wrapper. The wrapper's per-field accessor methods remain
///   inherent on the concrete type.
///
/// Generic code that reaches the view through the handle
/// (`handle.as_ref().reborrow()` or `.to_owned_message()`) adds
/// `M::View<'static>: ViewReborrow` as a bound at the use site, and generic
/// code that decodes a handle
/// ([`decode_view_handle`](Self::decode_view_handle)) adds
/// `M::View<'static>: `[`ViewLifetimeParametric`], which implies the former;
/// every generated view satisfies both. (Neither bound can live on the
/// trait itself: a `where Self::View<'static>: ViewReborrow` clause
/// currently trips a GAT normalization error, E0308 "expected
/// `MessageView<'a>`, found `MessageView<'static>`".)
///
/// # Implementing
///
/// Implementations are generated alongside the view and owned-view wrapper
/// (and are therefore gated with them). Hand-written implementations are only
/// needed for hand-written view types and must follow the same shape.
#[rustversion::attr(
    since(1.78),
    diagnostic::on_unimplemented(
        message = "`{Self}` does not implement `HasMessageView` — its message-view family was not generated or is not enabled",
        note = "the `HasMessageView` impl is emitted next to each message's view types: \
                regenerate the crate that defines `{Self}` with buffa 0.7.0 or newer and \
                views enabled — `generate_views(true)` (on by default) in a buffa-build / \
                buffa-codegen config, or `views=true` for protoc-gen-buffa",
        note = "if the defining crate feature-gates its generated impls, enabling its views \
                feature is enough — no regeneration needed"
    )
)]
pub trait HasMessageView: crate::Message + Sized {
    /// The zero-copy view of `Self`, borrowing from a buffer with lifetime
    /// `'a`.
    type View<'a>: MessageView<'a, Owned = Self> + Send + Sync;

    /// The generated `'static` owned-view handle for `Self`
    /// (`FooOwnedView`).
    type ViewHandle: From<OwnedView<Self::View<'static>>>
        + AsRef<OwnedView<Self::View<'static>>>
        + Send
        + Sync
        + 'static;

    /// Decode a borrowed [`View`](Self::View) from a byte slice.
    ///
    /// Convenience for generic code: lets a caller bounded only on
    /// `M: HasMessageView` write `M::decode_view(buf)` instead of the
    /// associated-type path
    /// `<M as HasMessageView>::View::decode_view(buf)`. The returned view
    /// borrows from `buf`. Reading the returned view (e.g.
    /// [`to_owned_message`](MessageView::to_owned_message)) requires
    /// [`MessageView`] in scope.
    ///
    /// Like the underlying [`MessageView::decode_view`], this does not
    /// enforce `max_message_size`; use
    /// [`decode_view_with_options`](Self::decode_view_with_options) for that.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] if the buffer contains invalid protobuf data or
    /// exceeds a default recursion, unknown-field, or element-memory limit.
    #[inline]
    fn decode_view(buf: &[u8]) -> Result<Self::View<'_>, DecodeError> {
        <Self::View<'_> as MessageView<'_>>::decode_view(buf)
    }

    /// Decode a borrowed [`View`](Self::View) under custom
    /// [`DecodeOptions`](crate::DecodeOptions) (recursion limit, max message
    /// size, unknown-field limit, and element-memory limit).
    ///
    /// Convenience for generic code; equivalent to
    /// [`DecodeOptions::decode_view::<M::View<'_>>`](crate::DecodeOptions::decode_view).
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] if the buffer is invalid or exceeds the
    /// configured limits.
    #[inline]
    fn decode_view_with_options<'a>(
        buf: &'a [u8],
        opts: &crate::DecodeOptions,
    ) -> Result<Self::View<'a>, DecodeError> {
        opts.decode_view(buf)
    }

    /// Decode a [`ViewHandle`](Self::ViewHandle) from a [`Bytes`] buffer.
    ///
    /// Convenience for generic code; equivalent to decoding an
    /// [`OwnedView<Self::View<'static>>`](OwnedView) and converting it with
    /// `From`.
    /// Like [`decode_view`](Self::decode_view), this does not enforce
    /// `max_message_size`; use
    /// [`decode_view_handle_with_options`](Self::decode_view_handle_with_options)
    /// for that.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] if the buffer contains invalid protobuf data or
    /// exceeds a default recursion, unknown-field, or element-memory limit.
    fn decode_view_handle(bytes: Bytes) -> Result<Self::ViewHandle, DecodeError>
    where
        Self::View<'static>: ViewLifetimeParametric,
    {
        Ok(Self::ViewHandle::from(
            OwnedView::<Self::View<'static>>::decode(bytes)?,
        ))
    }

    /// Decode a [`ViewHandle`](Self::ViewHandle) with custom
    /// [`DecodeOptions`](crate::DecodeOptions) (recursion limit, max message
    /// size, unknown-field limit, and element-memory limit).
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] if the buffer is invalid or exceeds the
    /// configured limits.
    fn decode_view_handle_with_options(
        bytes: Bytes,
        opts: &crate::DecodeOptions,
    ) -> Result<Self::ViewHandle, DecodeError>
    where
        Self::View<'static>: ViewLifetimeParametric,
    {
        Ok(Self::ViewHandle::from(
            OwnedView::<Self::View<'static>>::decode_with_options(bytes, opts)?,
        ))
    }
}

/// Produce a [`Bytes`] for a borrowed slice, preferring a zero-copy
/// [`Bytes::slice_ref`] into `source` when the slice lies within it.
///
/// Used by generated [`MessageView::to_owned_from_source`] for
/// `bytes_fields`. Empty slices return [`Bytes::new`]; slices outside
/// `source` (or `source = None`) fall back to [`Bytes::copy_from_slice`].
#[doc(hidden)]
#[inline]
pub fn bytes_from_source(source: Option<&Bytes>, slice: &[u8]) -> Bytes {
    if slice.is_empty() {
        return Bytes::new();
    }
    if let Some(b) = source {
        if let Some(shared) = try_slice_ref(b, slice) {
            return shared;
        }
    }
    Bytes::copy_from_slice(slice)
}

/// Zero-copy [`Bytes::slice_ref`] guarded by `slice_ref`'s own containment
/// precondition: returns `Some` only when `slice` lies entirely within
/// `backing`, so callers fall back to a copy rather than panic for slices
/// from elsewhere. Shared by [`bytes_from_source`] and the
/// [`Rope`](crate::Rope) backing-buffer capture.
///
/// The caller is responsible for excluding empty slices when an empty
/// result is not wanted (an empty slice's dangling pointer can spuriously
/// fall inside any range).
#[inline]
pub(crate) fn try_slice_ref(backing: &Bytes, slice: &[u8]) -> Option<Bytes> {
    let b_start = backing.as_ptr() as usize;
    let s_start = slice.as_ptr() as usize;
    let b_end = b_start.checked_add(backing.len())?;
    let s_end = s_start.checked_add(slice.len())?;
    (s_start >= b_start && s_end <= b_end).then(|| backing.slice_ref(slice))
}

// The `ViewEncode` twin of `write_sized` in message.rs; the two traits share
// no supertrait to write it once.
#[inline]
fn write_sized<'a, V: ViewEncode<'a>>(
    view: &V,
    size: u32,
    cache: &mut crate::SizeCache,
    buf: &mut impl EncodeSink,
) {
    crate::encode_sink::write_contiguous(
        size as usize,
        cache,
        buf,
        |cache, sink| view.write_to(cache, sink),
        |cache, sink| view.write_to(cache, sink),
    );
}

/// Serialize a [`MessageView`] directly from its borrowed fields.
///
/// Symmetric with [`Message`](crate::Message)'s two-pass
/// `compute_size` / `write_to` model, but the `&'a str` / `&'a [u8]` /
/// [`MapView`] / [`RepeatedView`] fields are written by borrow — no
/// owned-struct intermediary, no per-field `String`/`Vec<u8>` allocations.
///
/// Generated `*View<'a>` types implement this trait whenever views are
/// generated (`generate_views(true)`, the default). Serialization state
/// lives in the external [`SizeCache`](crate::SizeCache), not the view —
/// view structs hold no interior mutability and remain `Send + Sync`.
///
/// ## When to use
///
/// Reach for `ViewEncode` when the source data is already in memory and
/// you would otherwise allocate an owned message just to encode-then-drop
/// it — e.g. an RPC handler serializing from app state. If you already
/// hold the owned message, use [`Message::encode`](crate::Message::encode)
/// instead; the wire output is identical.
///
/// ```rust,ignore
/// let view = PersonView {
///     name: "borrowed",
///     tags: ["a", "b"].iter().copied().collect(),
///     ..Default::default()
/// };
/// let bytes = view.encode_to_vec();
/// ```
#[rustversion::attr(
    since(1.78),
    diagnostic::on_unimplemented(
        message = "`{Self}` does not implement `ViewEncode` — view types were not generated for this message",
        note = "ViewEncode is implemented on every generated `*View<'a>` type; enable `generate_views(true)` (on by default) in your buffa-build / buffa-codegen config"
    )
)]
pub trait ViewEncode<'a>: MessageView<'a> {
    /// Compute the encoded byte size of this view, recording nested
    /// sub-message sizes in `cache` for [`write_to`](Self::write_to)
    /// to consume.
    ///
    /// Most callers should use [`encode`](Self::encode) instead, which runs
    /// both passes with a fresh cache.
    fn compute_size(&self, cache: &mut crate::SizeCache) -> u32;

    /// Write this view's encoded bytes to a buffer, consuming
    /// nested-message sizes from `cache` (populated by a prior
    /// [`compute_size`](Self::compute_size) call on the same cache).
    ///
    /// Most callers should use [`encode`](Self::encode) instead. This is a
    /// low-level primitive: the 2 GiB size check
    /// ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)) lives in the
    /// provided encode entry points, so callers driving `compute_size` /
    /// `write_to` directly must validate the size themselves (via
    /// [`checked_encode_size`](crate::checked_encode_size)).
    ///
    /// An implementation must write exactly the number of bytes
    /// `compute_size` returned. The provided encode methods write a
    /// `BufMut` into space sized by `compute_size` and panic if `write_to`
    /// writes more; in debug builds they also panic if it writes fewer.
    fn write_to(&self, cache: &mut crate::SizeCache, buf: &mut impl EncodeSink);

    /// Compute size, then write. Primary view-encode entry point.
    ///
    /// The sink can be any [`BufMut`](bytes::BufMut) (contiguous output) or
    /// a [`Rope`](crate::Rope); a rope constructed with
    /// [`with_backing`](crate::Rope::with_backing) on the view's source
    /// buffer re-encodes large borrowed fields zero-copy.
    ///
    /// # Panics
    ///
    /// Panics if the encoded size exceeds the 2 GiB protobuf limit
    /// ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)) — see
    /// [`try_encode`](Self::try_encode) for the error-returning variant.
    /// Also panics, when `buf` is a [`BufMut`](bytes::BufMut), if a manual
    /// implementation's `write_to` produces more bytes than its
    /// `compute_size` declared, and in debug builds if it produces a
    /// different number.
    #[inline]
    fn encode(&self, buf: &mut impl EncodeSink) {
        self.try_encode(buf)
            .unwrap_or_else(|_| crate::message::encode_size_overflow())
    }

    /// Encode, returning an error instead of panicking if the encoded size
    /// exceeds the 2 GiB protobuf limit
    /// ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)).
    ///
    /// On `Err`, nothing is written to `buf`.
    ///
    /// # Errors
    ///
    /// Returns [`EncodeError::MessageTooLarge`](crate::EncodeError::MessageTooLarge)
    /// if the encoded size exceeds the limit.
    fn try_encode(&self, buf: &mut impl EncodeSink) -> Result<(), crate::EncodeError> {
        let mut cache = crate::SizeCache::new();
        let size = crate::message::checked_encode_size(self.compute_size(&mut cache))?;
        write_sized(self, size, &mut cache, buf);
        Ok(())
    }

    /// Encode using a caller-supplied [`SizeCache`](crate::SizeCache), for
    /// reuse across many encodes in a hot loop. Clears the cache first.
    ///
    /// # Panics
    ///
    /// Panics if the encoded size exceeds the 2 GiB protobuf limit
    /// ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)) — see
    /// [`try_encode_with_cache`](Self::try_encode_with_cache) for the
    /// error-returning variant.
    /// Also panics, when `buf` is a [`BufMut`](bytes::BufMut), if a manual
    /// implementation's `write_to` produces more bytes than its
    /// `compute_size` declared, and in debug builds if it produces a
    /// different number.
    #[inline]
    fn encode_with_cache(&self, cache: &mut crate::SizeCache, buf: &mut impl EncodeSink) {
        self.try_encode_with_cache(cache, buf)
            .unwrap_or_else(|_| crate::message::encode_size_overflow())
    }

    /// Encode with a caller-supplied [`SizeCache`](crate::SizeCache),
    /// returning an error instead of panicking if the encoded size exceeds
    /// the 2 GiB protobuf limit ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)).
    /// Clears the cache first.
    ///
    /// On `Err`, nothing is written to `buf`.
    ///
    /// # Errors
    ///
    /// Returns [`EncodeError::MessageTooLarge`](crate::EncodeError::MessageTooLarge)
    /// if the encoded size exceeds the limit.
    fn try_encode_with_cache(
        &self,
        cache: &mut crate::SizeCache,
        buf: &mut impl EncodeSink,
    ) -> Result<(), crate::EncodeError> {
        cache.clear();
        let size = crate::message::checked_encode_size(self.compute_size(cache))?;
        write_sized(self, size, cache, buf);
        Ok(())
    }

    /// Encode this view into `buf` only if its encoded size fits within
    /// `max_bytes`, using a single size pass that is then reused for the write.
    ///
    /// This avoids the double tree-walk that `try_encoded_len` + `encode`
    /// would require: one `compute_size` pass populates the
    /// [`SizeCache`](crate::SizeCache); the budget check happens before
    /// `write_to` runs, so on `Err` nothing is written to `buf`.
    ///
    /// Returns the encoded body length on success (excludes any length prefix
    /// you add for framing) — useful for metrics or frame sizing. Note that
    /// this return type is `u32`, unlike `try_encode`'s `()`. `max_bytes` is
    /// also `u32`; callers with a `usize` budget can cast with
    /// `u32::try_from(budget).unwrap_or(u32::MAX)`.
    ///
    /// # Errors
    ///
    /// - [`EncodeError::MessageTooLarge`](crate::EncodeError::MessageTooLarge)
    ///   if the encoded size exceeds the 2 GiB protobuf limit
    ///   ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)).
    ///   `MessageTooLarge` takes precedence if both limits are exceeded.
    /// - [`EncodeError::ExceedsBudget`](crate::EncodeError::ExceedsBudget)
    ///   if the encoded size is within the protobuf limit but exceeds
    ///   `max_bytes`.
    fn try_encode_bounded(
        &self,
        max_bytes: u32,
        buf: &mut impl EncodeSink,
    ) -> Result<u32, crate::EncodeError> {
        let mut cache = crate::SizeCache::new();
        self.try_encode_bounded_with_cache(max_bytes, &mut cache, buf)
    }

    /// Like [`try_encode_bounded`](Self::try_encode_bounded) but reuses an
    /// existing [`SizeCache`](crate::SizeCache), clearing it first.
    ///
    /// Prefer
    /// [`SizeCachePool::try_encode_view_bounded`](crate::SizeCachePool::try_encode_view_bounded)
    /// for hot-loop use — the pool amortizes the cache's spill allocation.
    ///
    /// # Errors
    ///
    /// Same as [`try_encode_bounded`](Self::try_encode_bounded).
    fn try_encode_bounded_with_cache(
        &self,
        max_bytes: u32,
        cache: &mut crate::SizeCache,
        buf: &mut impl EncodeSink,
    ) -> Result<u32, crate::EncodeError> {
        cache.clear();
        let len = crate::message::checked_encode_size(self.compute_size(cache))?;
        if len > max_bytes {
            return Err(crate::EncodeError::ExceedsBudget { len, max_bytes });
        }
        write_sized(self, len, cache, buf);
        Ok(len)
    }

    /// Compute the encoded byte size of this view.
    ///
    /// Walks the view tree, discarding the intermediate
    /// [`SizeCache`](crate::SizeCache). If you also intend to encode,
    /// prefer [`encode`](Self::encode) or [`encode_to_vec`](Self::encode_to_vec)
    /// — they do a single size pass and reuse the cache for the write.
    ///
    /// # Panics
    ///
    /// Panics if the encoded size exceeds the 2 GiB protobuf limit
    /// ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)) — see
    /// [`try_encoded_len`](Self::try_encoded_len) for the error-returning
    /// variant.
    #[inline]
    #[must_use]
    fn encoded_len(&self) -> u32 {
        self.try_encoded_len()
            .unwrap_or_else(|_| crate::message::encode_size_overflow())
    }

    /// Compute the encoded byte size, returning an error instead of
    /// panicking if it exceeds the 2 GiB protobuf limit
    /// ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)).
    ///
    /// # Errors
    ///
    /// Returns [`EncodeError::MessageTooLarge`](crate::EncodeError::MessageTooLarge)
    /// if the encoded size exceeds the limit.
    fn try_encoded_len(&self) -> Result<u32, crate::EncodeError> {
        crate::message::checked_encode_size(self.compute_size(&mut crate::SizeCache::new()))
    }

    /// Encode this view as a length-delimited byte sequence.
    ///
    /// # Panics
    ///
    /// Panics if the encoded size exceeds the 2 GiB protobuf limit
    /// ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)); the check runs
    /// before the length prefix is written, so nothing reaches `buf` on
    /// failure. See
    /// [`try_encode_length_delimited`](Self::try_encode_length_delimited)
    /// for the error-returning variant.
    /// Also panics, when `buf` is a [`BufMut`](bytes::BufMut), if a manual
    /// implementation's `write_to` produces more bytes than its
    /// `compute_size` declared, and in debug builds if it produces a
    /// different number.
    #[inline]
    fn encode_length_delimited(&self, buf: &mut impl EncodeSink) {
        self.try_encode_length_delimited(buf)
            .unwrap_or_else(|_| crate::message::encode_size_overflow())
    }

    /// Encode as a length-delimited byte sequence, returning an error
    /// instead of panicking if the encoded size exceeds the 2 GiB protobuf
    /// limit ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)).
    ///
    /// On `Err`, nothing is written to `buf`.
    ///
    /// # Errors
    ///
    /// Returns [`EncodeError::MessageTooLarge`](crate::EncodeError::MessageTooLarge)
    /// if the encoded size exceeds the limit.
    fn try_encode_length_delimited(
        &self,
        buf: &mut impl EncodeSink,
    ) -> Result<(), crate::EncodeError> {
        let mut cache = crate::SizeCache::new();
        let len = crate::message::checked_encode_size(self.compute_size(&mut cache))?;
        crate::encoding::encode_varint(u64::from(len), buf);
        write_sized(self, len, &mut cache, buf);
        Ok(())
    }

    /// Encode this view to a new `Vec<u8>`.
    ///
    /// # Panics
    ///
    /// Panics if the encoded size exceeds the 2 GiB protobuf limit
    /// ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)) — see
    /// [`try_encode_to_vec`](Self::try_encode_to_vec) for the
    /// error-returning variant. Also panics if a manual
    /// implementation's `write_to` produces more bytes than its
    /// `compute_size` declared, and in debug builds if it produces a
    /// different number.
    // Direct body rather than delegating to try_encode_to_vec — the
    // Result<Vec<u8>> niche survives inlining and costs measurably in
    // callers; see Message::encode_to_vec for the measurement.
    #[inline]
    #[must_use]
    fn encode_to_vec(&self) -> alloc::vec::Vec<u8> {
        let mut cache = crate::SizeCache::new();
        let size = match crate::message::checked_encode_size(self.compute_size(&mut cache)) {
            Ok(size) => size as usize,
            Err(_) => crate::message::encode_size_overflow(),
        };
        let buf =
            crate::encode_sink::write_to_new_vec(size, |sink| self.write_to(&mut cache, sink));
        crate::message::debug_assert_two_pass(buf.len(), size);
        buf
    }

    /// Encode to a new `Vec<u8>`, returning an error instead of panicking
    /// if the encoded size exceeds the 2 GiB protobuf limit
    /// ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)).
    ///
    /// # Errors
    ///
    /// Returns [`EncodeError::MessageTooLarge`](crate::EncodeError::MessageTooLarge)
    /// if the encoded size exceeds the limit.
    ///
    /// # Panics
    ///
    /// Panics if a manual implementation's `write_to` produces more
    /// bytes than its `compute_size` declared, and in debug builds if it
    /// produces a different number.
    fn try_encode_to_vec(&self) -> Result<alloc::vec::Vec<u8>, crate::EncodeError> {
        let mut cache = crate::SizeCache::new();
        let size = crate::message::checked_encode_size(self.compute_size(&mut cache))? as usize;
        let buf =
            crate::encode_sink::write_to_new_vec(size, |sink| self.write_to(&mut cache, sink));
        crate::message::debug_assert_two_pass(buf.len(), size);
        Ok(buf)
    }

    /// Encode this view to a new [`bytes::Bytes`].
    ///
    /// This is `Bytes::from(self.encode_to_vec())`, zero-copy for the
    /// exactly-sized vector; an implementation overriding
    /// [`encode_to_vec`](Self::encode_to_vec) must not call this from it.
    ///
    /// # Panics
    ///
    /// Panics if the encoded size exceeds the 2 GiB protobuf limit
    /// ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)) — see
    /// [`try_encode_to_bytes`](Self::try_encode_to_bytes) for the
    /// error-returning variant. Also panics if a manual
    /// implementation's `write_to` produces more bytes than its
    /// `compute_size` declared, and in debug builds if it produces a
    /// different number.
    // Via `Vec<u8>` — see `Message::encode_to_bytes`.
    #[inline]
    #[must_use]
    fn encode_to_bytes(&self) -> Bytes {
        Bytes::from(self.encode_to_vec())
    }

    /// Encode to a new [`bytes::Bytes`], returning an error instead of
    /// panicking if the encoded size exceeds the 2 GiB protobuf limit
    /// ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)).
    ///
    /// # Errors
    ///
    /// Returns [`EncodeError::MessageTooLarge`](crate::EncodeError::MessageTooLarge)
    /// if the encoded size exceeds the limit.
    ///
    /// # Panics
    ///
    /// Panics if a manual implementation's `write_to` produces more
    /// bytes than its `compute_size` declared, and in debug builds if it
    /// produces a different number.
    fn try_encode_to_bytes(&self) -> Result<Bytes, crate::EncodeError> {
        self.try_encode_to_vec().map(Bytes::from)
    }
}

/// Provides access to a lazily-initialized default view instance.
///
/// View types implement this trait so that [`MessageFieldView`] can
/// dereference to a default when unset, just as [`MessageField`](crate::MessageField)
/// does for owned types via [`DefaultInstance`](crate::DefaultInstance).
///
/// Generated view types like `FooView<'a>` contain only covariant borrows
/// (`&'a str`, `&'a [u8]`, etc.). A default view holds only `'static` data
/// (`""`, `&[]`, `0`), so an implementation stores a single
/// `&'static FooView<'static>` and returns it at the caller's lifetime via
/// ordinary covariant subtyping — the compiler verifies covariance at the
/// `impl` site, so no `unsafe` is required.
///
/// # Recommended implementation
///
/// The pattern codegen uses (and the recommended pattern for hand-written
/// view types) stores the instance in a static
/// [`once_cell::race::OnceBox`] (re-exported as
/// `::buffa::__private::OnceBox`):
///
/// ```rust,ignore
/// impl<'v> DefaultViewInstance for MyView<'v> {
///     fn default_view_instance<'a>() -> &'a Self
///     where
///         Self: 'a,
///     {
///         static VALUE: ::buffa::__private::OnceBox<MyView<'static>>
///             = ::buffa::__private::OnceBox::new();
///         VALUE.get_or_init(|| Box::new(<MyView<'static>>::default()))
///     }
/// }
/// ```
///
/// The return expression has type `&'static MyView<'static>`; the compiler
/// coerces it to `&'a MyView<'v>` iff `MyView` is covariant in `'v` —
/// non-covariant view types fail to compile here rather than risk an
/// unsound cast.
///
/// # Non-covariant types are rejected
///
/// A type that is invariant in its lifetime parameter cannot satisfy the
/// recommended pattern, because the `&'static T<'static> → &'a T<'v>`
/// coercion is refused:
///
/// ```compile_fail
/// # use core::marker::PhantomData;
/// // `fn(&'v ()) -> &'v ()` is invariant in 'v, making `Invariant<'v>` invariant.
/// struct Invariant<'v>(PhantomData<fn(&'v ()) -> &'v ()>);
/// static INST: Invariant<'static> = Invariant(PhantomData);
///
/// impl<'v> buffa::view::DefaultViewInstance for Invariant<'v> {
///     fn default_view_instance<'a>() -> &'a Self where Self: 'a {
///         // error: lifetime may not live long enough
///         //   note: requirement occurs because of the type `Invariant<'_>`,
///         //         which makes the generic argument `'_` invariant
///         &INST
///     }
/// }
/// ```
pub trait DefaultViewInstance {
    /// Return a reference to the single default view instance.
    ///
    /// The lifetime `'a` is caller-chosen up to `Self: 'a`, so a
    /// `FooView<'v>` can serve its `'static` default at any `'a ≤ 'v`.
    fn default_view_instance<'a>() -> &'a Self
    where
        Self: 'a;
}

/// Implement [`DefaultViewInstance`] for a generated view type via a
/// lazily-initialized `OnceBox<FooView<'static>>` singleton.
///
/// Emitted by generated code (one invocation per view struct). The static
/// holds the `'static` instantiation; returning it at any shorter `'a` is
/// sound because view lifetimes are covariant.
///
/// ```rust,ignore
/// buffa::impl_default_view_instance!(MyMessageView);
/// ```
#[macro_export]
macro_rules! impl_default_view_instance {
    ($ty:ident) => {
        impl<'v> $crate::DefaultViewInstance for $ty<'v> {
            fn default_view_instance<'a>() -> &'a Self
            where
                Self: 'a,
            {
                static VALUE: $crate::__private::OnceBox<$ty<'static>> =
                    $crate::__private::OnceBox::new();
                VALUE.get_or_init(|| {
                    $crate::alloc::boxed::Box::new(
                        <$ty<'static> as ::core::default::Default>::default(),
                    )
                })
            }
        }
    };
}

/// A borrowed view of an optional message field.
///
/// Analogous to [`MessageField<T>`](crate::MessageField) but for the view
/// layer. Like `MessageField`, the inner view is **boxed** — recursive
/// message types (`Foo { NestedMessage { corecursive: Foo } }`) would
/// otherwise have infinite size. The box is API-transparent: `Deref`
/// returns `&V`, and `set()` takes `V` by value.
///
/// When `V` implements [`DefaultViewInstance`], this type implements
/// [`Deref<Target = V>`](core::ops::Deref), returning a reference to a
/// static default instance when the field is unset — making view code
/// identical to owned code for field access:
///
/// ```rust,ignore
/// // Both work the same, regardless of whether `address` is set:
/// let city = owned_msg.address.city;    // MessageField<Address>
/// let city = view_msg.address.city;     // MessageFieldView<AddressView>
/// ```
///
/// The lifetime of the contained view type `V` (e.g. `AddressView<'a>`)
/// ties this to the input buffer — no separate lifetime parameter is
/// needed here.
#[derive(Clone, Debug)]
pub struct MessageFieldView<V> {
    inner: Option<alloc::boxed::Box<V>>,
}

impl<V> MessageFieldView<V> {
    /// An unset field (the default).
    #[inline]
    pub const fn unset() -> Self {
        Self { inner: None }
    }

    /// A set field with the given view value.
    #[inline]
    pub fn set(v: V) -> Self {
        Self {
            inner: Some(alloc::boxed::Box::new(v)),
        }
    }

    /// Alias for [`set`](Self::set), mirroring owned
    /// [`MessageField::some`](crate::MessageField::some).
    #[inline]
    pub fn some(v: V) -> Self {
        Self::set(v)
    }

    /// Returns `true` if the field has a value.
    #[inline]
    pub const fn is_set(&self) -> bool {
        self.inner.is_some()
    }

    /// Returns `true` if the field has no value.
    #[inline]
    pub const fn is_unset(&self) -> bool {
        self.inner.is_none()
    }

    /// Get a reference to the inner view, or `None` if unset.
    #[inline]
    pub fn as_option(&self) -> Option<&V> {
        self.inner.as_deref()
    }

    /// Get a mutable reference to the inner view, or `None` if unset.
    ///
    /// Used by generated decode code to merge a second occurrence of a
    /// message field into an existing value (proto merge semantics).
    #[inline]
    pub fn as_mut(&mut self) -> Option<&mut V> {
        self.inner.as_deref_mut()
    }
}

impl<'a, V: ViewEncode<'a>> MessageFieldView<V> {
    /// Forward to the inner view's [`compute_size`](ViewEncode::compute_size),
    /// or `0` if unset. Generated `compute_size` calls this for nested-message
    /// fields, mirroring [`MessageField`](crate::MessageField) on the owned side.
    #[inline]
    pub fn compute_size(&self, cache: &mut crate::SizeCache) -> u32 {
        self.inner.as_deref().map_or(0, |v| v.compute_size(cache))
    }

    /// Forward to the inner view's [`write_to`](ViewEncode::write_to);
    /// no-op if unset.
    #[inline]
    pub fn write_to(&self, cache: &mut crate::SizeCache, buf: &mut impl EncodeSink) {
        if let Some(v) = self.inner.as_deref() {
            v.write_to(cache, buf);
        }
    }
}

impl<V> Default for MessageFieldView<V> {
    #[inline]
    fn default() -> Self {
        Self::unset()
    }
}

impl<V> From<V> for MessageFieldView<V> {
    #[inline]
    fn from(v: V) -> Self {
        Self::set(v)
    }
}

impl<V: DefaultViewInstance> core::ops::Deref for MessageFieldView<V> {
    type Target = V;

    #[inline]
    fn deref(&self) -> &V {
        self.inner
            .as_deref()
            .unwrap_or_else(V::default_view_instance)
    }
}

/// Presence-aware equality, matching [`MessageField`](crate::MessageField):
/// two unset fields are equal, two set fields are equal when their views are,
/// and an unset field never equals a set one, not even one set to the default,
/// since only the set field is on the wire. Compare `*a == *b` (needs
/// [`DefaultViewInstance`]) to ignore presence.
///
/// `view_a == view_b` agrees with
/// `view_a.to_owned_message() == view_b.to_owned_message()`.
impl<V: PartialEq> PartialEq for MessageFieldView<V> {
    fn eq(&self, other: &Self) -> bool {
        // Presence is part of the value, as for `MessageField`: an unset field
        // differs from one set to its default.
        match (&self.inner, &other.inner) {
            // Two unset fields are equal regardless of whether V::PartialEq is
            // reflexive (e.g. a view containing an f64 NaN).
            (None, None) => true,
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
    }
}

impl<V: Eq> Eq for MessageFieldView<V> {}

/// Hashes presence and the view, as `Option<&V>` does, so that it agrees with
/// `==`, like [`MessageField`](crate::MessageField)'s `Hash`.
impl<V: core::hash::Hash> core::hash::Hash for MessageFieldView<V> {
    #[inline]
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.as_option().hash(state);
    }
}

// ---------------------------------------------------------------------------
// Lazy views (generated under the `lazy_views` codegen option)
// ---------------------------------------------------------------------------

/// The trait implemented by generated lazy view types (`FooLazyView<'a>`).
///
/// Lazy views are a separate, additive type family generated alongside the
/// eager `FooView` family under the `lazy_views` codegen option. Where
/// [`MessageView`]'s contract is "decode succeeded ⇒ the whole tree was
/// validated", a lazy view's [`decode_lazy`](Self::decode_lazy) performs a
/// single non-recursive scan over the message's own fields: scalar, string,
/// and bytes fields are borrowed exactly as in the eager view, while nested
/// and repeated message fields are *recorded* as undecoded byte ranges (see
/// [`LazyMessageFieldView`] / [`LazyRepeatedView`]) and decoded only on
/// access. Deferred validation is therefore visible in the type and trait
/// bound — generic code over `MessageView` never silently inherits it.
///
/// Generated lazy-view structs may gain fields across releases; see the
/// [struct evolution policy on `Message`](crate::Message#struct-evolution-policy).
pub trait LazyMessageView<'a>: Sized {
    /// The corresponding owned message type.
    type Owned: crate::Message;

    /// Decode a lazy view from `buf`: one scan over the message's own
    /// fields, deferring nested message fields.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] if the message's *own* fields are malformed,
    /// or [`DecodeError::ElementMemoryLimitExceeded`] if recording its
    /// repeated elements exceeds the default element-memory budget — the
    /// `Vec` of deferred byte ranges is real memory even though the elements
    /// themselves are not decoded yet. Deferred sub-message bytes are
    /// **not** validated here; they surface errors on access.
    fn decode_lazy(buf: &'a [u8]) -> Result<Self, DecodeError>;

    /// Decode a lazy view under custom decode limits.
    ///
    /// Used by [`DecodeOptions::decode_lazy_view`](crate::DecodeOptions::decode_lazy_view).
    /// The budgets remaining at each deferred field's position are recorded
    /// and charged when that field is accessed, so custom limits flow through
    /// deferred decoding. The default implementation delegates to
    /// [`decode_lazy`](Self::decode_lazy) and **ignores the context**;
    /// generated code always overrides it.
    ///
    /// # Errors
    ///
    /// Same contract as [`decode_lazy`](Self::decode_lazy), plus
    /// [`DecodeError::RecursionLimitExceeded`],
    /// [`DecodeError::UnknownFieldLimitExceeded`], or
    /// [`DecodeError::ElementMemoryLimitExceeded`] when `ctx`'s budgets are
    /// exhausted by the message's own fields.
    fn decode_lazy_with_ctx(
        buf: &'a [u8],
        ctx: crate::DecodeContext<'_>,
    ) -> Result<Self, DecodeError> {
        let _ = ctx;
        Self::decode_lazy(buf)
    }

    /// Merge fields decoded from `buf` into this view (proto merge
    /// semantics: singular scalars last-wins, repeated append, deferred
    /// message fragments accumulate).
    ///
    /// Used by [`LazyMessageFieldView::get`] to reassemble a field whose
    /// value was split across multiple wire occurrences — application code
    /// rarely calls this directly.
    ///
    /// # Errors
    ///
    /// Same contract as [`decode_lazy_with_ctx`](Self::decode_lazy_with_ctx).
    fn merge_lazy(
        &mut self,
        buf: &'a [u8],
        ctx: crate::DecodeContext<'_>,
    ) -> Result<(), DecodeError>;

    /// Convert this view to the owned message type.
    ///
    /// This decodes every deferred sub-message, so it is where deferred
    /// validation errors surface. Each deferred subtree decodes under its
    /// own replayed unknown-field allowance (see
    /// [`LazyMessageFieldView::get`]), so the conversion's total
    /// unknown-field records are bounded per subtree, not globally as in an
    /// eager decode.
    ///
    /// # Errors
    ///
    /// Returns the [`DecodeError`] that accessing a malformed or
    /// over-budget deferred field would have reported. Unlike
    /// [`MessageView::to_owned_message`], this conversion can genuinely
    /// fail for a wire-decoded lazy view: deferred subtrees were never
    /// validated (or charged against the unknown-field allowance) at
    /// decode time, so their errors surface here.
    fn to_owned_message(&self) -> Result<Self::Owned, DecodeError>;
}

/// Fragments of one singular message field. `Many` only arises when an
/// encoder split the field across occurrences, keeping the common
/// single-occurrence path allocation-free.
#[derive(Clone)]
enum LazyFragments<'a> {
    None,
    One(&'a [u8]),
    Many(alloc::vec::Vec<&'a [u8]>),
}

/// A deferred view of a singular message field on a lazy view.
///
/// Unlike [`MessageFieldView`] — which eagerly decodes (and boxes) the
/// sub-message during decode — this stores only the field's undecoded wire
/// bytes and decodes a fresh `V` on each [`get`](Self::get), so decoding the
/// enclosing message does not allocate or recurse into sub-messages the
/// caller never reads.
///
/// `get` returns a freshly-decoded view each call (views are thin borrows,
/// so this is cheap) and does not cache — bind the result when reading
/// several fields.
///
/// # Merge semantics
///
/// A singular message field may legally appear more than once on the wire;
/// decoders must merge the occurrences. This type stores each occurrence's
/// bytes as a separate fragment and [`get`](Self::get) replays them in order
/// (decode the first, [`LazyMessageView::merge_lazy`] the rest), so the
/// result matches the eager and owned decoders.
///
/// # Deferred validation and budgets
///
/// The fragment bytes are *not* validated when the enclosing view is
/// decoded; a malformed sub-message surfaces as a [`DecodeError`] from
/// [`get`](Self::get). The recursion budget, unknown-field allowance, and
/// element-memory budget remaining when the field was recorded are stored
/// alongside the fragments,
/// and each access replays them as a fresh per-subtree budget (see
/// [`get`](Self::get) for the approximation this implies). Deep lazy chains
/// fail with [`DecodeError::RecursionLimitExceeded`] at the same boundary as
/// the eager decoder, and custom limits passed to the enclosing
/// [`decode_lazy_with_ctx`](LazyMessageView::decode_lazy_with_ctx) flow
/// through.
///
/// # Re-encoding
///
/// `ViewEncode` on the enclosing lazy view replays the recorded fragments
/// byte-for-byte **without validating them** — re-encoding a never-accessed
/// malformed field round-trips its bytes silently.
pub struct LazyMessageFieldView<'a, V> {
    raw: LazyFragments<'a>,
    depth: u32,
    allowance: usize,
    elem_allowance: usize,
    reject_unknown_fields: bool,
    _marker: core::marker::PhantomData<fn() -> V>,
}

impl<'a, V> LazyMessageFieldView<'a, V> {
    /// An unset field (the default).
    #[inline]
    pub const fn unset() -> Self {
        Self {
            raw: LazyFragments::None,
            // Sentinels: the first `push_fragment` lowers these to its
            // recorded budgets, so custom limits above the defaults aren't
            // clamped.
            depth: u32::MAX,
            allowance: usize::MAX,
            elem_allowance: usize::MAX,
            reject_unknown_fields: false,
            _marker: core::marker::PhantomData,
        }
    }

    /// A set field carrying the sub-message's undecoded wire bytes, with the
    /// default recursion, unknown-field, and element-memory budgets for
    /// access.
    #[inline]
    pub const fn from_bytes(raw: &'a [u8]) -> Self {
        Self {
            raw: LazyFragments::One(raw),
            depth: crate::RECURSION_LIMIT,
            allowance: crate::DEFAULT_UNKNOWN_FIELD_LIMIT,
            elem_allowance: crate::DEFAULT_ELEMENT_MEMORY_LIMIT,
            reject_unknown_fields: false,
            _marker: core::marker::PhantomData,
        }
    }

    /// Append one wire occurrence of the field (used by generated
    /// `decode_lazy`). Fragments accumulate in wire order; [`get`](Self::get)
    /// merges them. `ctx` carries the recursion budget and unknown-field
    /// allowance remaining at the record site; the smallest pushed budgets
    /// are charged on access.
    #[doc(hidden)]
    #[inline]
    pub fn push_fragment(&mut self, raw: &'a [u8], ctx: crate::DecodeContext<'_>) {
        self.depth = self.depth.min(ctx.depth());
        self.allowance = self.allowance.min(ctx.remaining_unknown_fields());
        self.reject_unknown_fields |= ctx.rejects_unknown_fields();
        if let Some(remaining) = ctx.remaining_element_memory() {
            self.elem_allowance = self.elem_allowance.min(remaining);
        }
        self.raw = match core::mem::replace(&mut self.raw, LazyFragments::None) {
            LazyFragments::None => LazyFragments::One(raw),
            LazyFragments::One(first) => LazyFragments::Many(alloc::vec![first, raw]),
            LazyFragments::Many(mut frags) => {
                frags.push(raw);
                LazyFragments::Many(frags)
            }
        };
    }

    /// Whether the field is present.
    #[inline]
    pub const fn is_set(&self) -> bool {
        !matches!(self.raw, LazyFragments::None)
    }

    /// Whether the field has no value.
    #[inline]
    pub const fn is_unset(&self) -> bool {
        matches!(self.raw, LazyFragments::None)
    }

    /// The undecoded wire fragments, in wire order (empty if unset).
    ///
    /// A singular message field that appeared exactly once on the wire — the
    /// common case — yields one fragment. Encoders that split the field
    /// across multiple occurrences yield one fragment per occurrence;
    /// [`get`](Self::get) merges them per proto semantics.
    #[inline]
    pub fn fragments(&self) -> &[&'a [u8]] {
        match &self.raw {
            LazyFragments::None => &[],
            LazyFragments::One(raw) => core::slice::from_ref(raw),
            LazyFragments::Many(frags) => frags,
        }
    }
}

impl<'a, V: LazyMessageView<'a>> LazyMessageFieldView<'a, V> {
    /// Decode and return the sub-message view, or `None` if unset.
    ///
    /// Multiple wire fragments are merged per proto semantics (see the type
    /// docs). The view is re-decoded on every call; there is no cache — bind
    /// the result when reading several fields. Note the shape difference
    /// from [`LazyRepeatedView::get`], which returns `Option<Result<V, _>>`.
    ///
    /// Each access rebuilds a fresh decode context from the budgets recorded
    /// at decode time, so every deferred subtree independently gets the full
    /// recorded unknown-field allowance and element-memory budget rather than
    /// sharing one pool with its siblings (the original decode call's shared
    /// budgets are gone by access time). Both are therefore *per-subtree*
    /// bounds on the lazy path, not the global decode-time caps the eager
    /// decoder enforces: a full traversal can materialize records
    /// proportional to input size, where eager
    /// [`decode_view`](crate::DecodeOptions::decode_view) rejects such input
    /// up front. Prefer the eager path for untrusted input if that global
    /// bound matters.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] if the deferred bytes are not a valid
    /// encoding of `V` — validation happens here, not when the enclosing
    /// view was decoded — [`DecodeError::RecursionLimitExceeded`] when the
    /// recursion budget recorded at decode time is exhausted,
    /// [`DecodeError::UnknownFieldLimitExceeded`] when the unknown-field
    /// allowance is, or [`DecodeError::ElementMemoryLimitExceeded`] when the
    /// element-memory budget is.
    #[inline]
    pub fn get(&self) -> Result<Option<V>, DecodeError> {
        let allowance = core::cell::Cell::new(self.allowance);
        let elem = core::cell::Cell::new(self.elem_allowance);
        let ctx = crate::DecodeContext::new(self.depth, &allowance)
            .with_unknown_field_rejection(self.reject_unknown_fields)
            .with_element_memory(&elem);
        match &self.raw {
            LazyFragments::None => Ok(None),
            LazyFragments::One(raw) => V::decode_lazy_with_ctx(raw, ctx).map(Some),
            LazyFragments::Many(frags) => {
                // `Many` always holds ≥ 2 fragments (see `push_fragment`);
                // the guard is belt-and-suspenders.
                let mut iter = frags.iter();
                let Some(first) = iter.next() else {
                    return Ok(None);
                };
                let mut view = V::decode_lazy_with_ctx(first, ctx)?;
                for frag in iter {
                    view.merge_lazy(frag, ctx)?;
                }
                Ok(Some(view))
            }
        }
    }

    /// Like [`get`](Self::get), but an unset field decodes to the default
    /// view — the lazy analogue of [`MessageFieldView`]'s deref-to-default,
    /// for the common read path:
    ///
    /// ```rust,ignore
    /// let city = view.address.get_or_default()?.city;
    /// ```
    ///
    /// # Errors
    ///
    /// Same as [`get`](Self::get).
    #[inline]
    pub fn get_or_default(&self) -> Result<V, DecodeError>
    where
        V: Default,
    {
        Ok(self.get()?.unwrap_or_default())
    }
}

impl<V> Clone for LazyMessageFieldView<'_, V> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            raw: self.raw.clone(),
            depth: self.depth,
            allowance: self.allowance,
            elem_allowance: self.elem_allowance,
            reject_unknown_fields: self.reject_unknown_fields,
            _marker: core::marker::PhantomData,
        }
    }
}
impl<V> Default for LazyMessageFieldView<'_, V> {
    #[inline]
    fn default() -> Self {
        Self::unset()
    }
}
impl<V> core::fmt::Debug for LazyMessageFieldView<'_, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LazyMessageFieldView")
            .field("is_set", &self.is_set())
            .field("fragments", &self.fragments().len())
            .finish()
    }
}

/// A deferred view of a repeated message field on a lazy view.
///
/// Holds the wire byte-slice of each element (cheap pointers) and decodes a
/// fresh element view on access ([`get`](Self::get)) or iteration
/// ([`iter`](Self::iter)), instead of eagerly decoding every element into a
/// `Vec` like [`RepeatedView`].
///
/// Element bytes are *not* validated when the enclosing view is decoded; a
/// malformed element surfaces as a [`DecodeError`] from `get`/`iter`. Unlike
/// [`RepeatedView`], this type is not slice-backed: there is no `Deref` or
/// indexing, use `get`/`iter`/`len`. Budgets and re-encoding behave as on
/// [`LazyMessageFieldView`].
pub struct LazyRepeatedView<'a, V> {
    elements: alloc::vec::Vec<&'a [u8]>,
    depth: u32,
    allowance: usize,
    elem_allowance: usize,
    reject_unknown_fields: bool,
    _marker: core::marker::PhantomData<fn() -> V>,
}

impl<'a, V> LazyRepeatedView<'a, V> {
    /// An empty repeated field.
    #[inline]
    pub fn new() -> Self {
        Self {
            elements: alloc::vec::Vec::new(),
            // Sentinels — see `LazyMessageFieldView::unset`.
            depth: u32::MAX,
            allowance: usize::MAX,
            elem_allowance: usize::MAX,
            reject_unknown_fields: false,
            _marker: core::marker::PhantomData,
        }
    }

    /// Number of elements.
    #[inline]
    pub fn len(&self) -> usize {
        self.elements.len()
    }

    /// Whether the field has no elements.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    /// The undecoded wire bytes of each element, in wire order.
    #[inline]
    pub fn raw_elements(&self) -> &[&'a [u8]] {
        &self.elements
    }

    /// Append an element's undecoded bytes (used by generated `decode_lazy`).
    /// `ctx` carries the recursion budget, unknown-field allowance, and
    /// element-memory budget remaining at the record site; the smallest
    /// pushed budgets are charged on access.
    #[doc(hidden)]
    #[inline]
    pub fn push_bytes(&mut self, raw: &'a [u8], ctx: crate::DecodeContext<'_>) {
        self.depth = self.depth.min(ctx.depth());
        self.allowance = self.allowance.min(ctx.remaining_unknown_fields());
        self.reject_unknown_fields |= ctx.rejects_unknown_fields();
        if let Some(remaining) = ctx.remaining_element_memory() {
            self.elem_allowance = self.elem_allowance.min(remaining);
        }
        self.elements.push(raw);
    }
}

/// Decode one deferred element under a fresh context carrying the budgets
/// recorded at decode time. Each access decodes independently, so each gets
/// the full recorded allowance — a per-subtree bound, not the eager
/// decoder's shared global pool (see [`LazyMessageFieldView::get`]).
#[inline]
fn decode_deferred<'a, V: LazyMessageView<'a>>(
    raw: &'a [u8],
    depth: u32,
    allowance: usize,
    elem_allowance: usize,
    reject_unknown_fields: bool,
) -> Result<V, DecodeError> {
    let cell = core::cell::Cell::new(allowance);
    let elem = core::cell::Cell::new(elem_allowance);
    V::decode_lazy_with_ctx(
        raw,
        crate::DecodeContext::new(depth, &cell)
            .with_unknown_field_rejection(reject_unknown_fields)
            .with_element_memory(&elem),
    )
}

impl<'a, V: LazyMessageView<'a>> LazyRepeatedView<'a, V> {
    /// Decode the element at `index`, or `None` if out of range.
    ///
    /// Re-decodes on every call (no cache) — bind the result when reading
    /// multiple fields, and avoid calling it inside a tight loop over the
    /// same index. Note the shape difference from
    /// [`LazyMessageFieldView::get`], which returns `Result<Option<V>, _>`.
    #[inline]
    pub fn get(&self, index: usize) -> Option<Result<V, DecodeError>> {
        self.elements.get(index).map(|b| {
            decode_deferred(
                b,
                self.depth,
                self.allowance,
                self.elem_allowance,
                self.reject_unknown_fields,
            )
        })
    }

    /// Like [`get`](Self::get) with the layers flipped to match
    /// [`LazyMessageFieldView::get`]'s `Result<Option<_>, _>` shape:
    /// out-of-range yields `Ok(None)`.
    ///
    /// # Errors
    ///
    /// Same as [`get`](Self::get).
    #[inline]
    pub fn try_get(&self, index: usize) -> Result<Option<V>, DecodeError> {
        self.get(index).transpose()
    }

    /// Iterate the elements, decoding each on the fly.
    ///
    /// Yields `Result<V, DecodeError>` — element bytes are validated here,
    /// not when the enclosing view was decoded. Each pass over the iterator
    /// re-decodes the elements (no cache).
    #[inline]
    pub fn iter(&self) -> LazyRepeatedIter<'_, 'a, V> {
        LazyRepeatedIter {
            inner: self.elements.iter(),
            depth: self.depth,
            allowance: self.allowance,
            elem_allowance: self.elem_allowance,
            reject_unknown_fields: self.reject_unknown_fields,
            _marker: core::marker::PhantomData,
        }
    }
}

impl<'s, 'a, V: LazyMessageView<'a>> IntoIterator for &'s LazyRepeatedView<'a, V> {
    type Item = Result<V, DecodeError>;
    type IntoIter = LazyRepeatedIter<'s, 'a, V>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Iterator over a [`LazyRepeatedView`], decoding each element on access.
///
/// [`nth`](Iterator::nth), [`nth_back`](DoubleEndedIterator::nth_back),
/// [`count`](Iterator::count) and [`last`](Iterator::last) skip elements
/// without decoding them, so a skipped element is not validated: a malformed
/// element is reported only when it is yielded.
#[derive(Clone)]
pub struct LazyRepeatedIter<'s, 'a, V> {
    inner: core::slice::Iter<'s, &'a [u8]>,
    depth: u32,
    allowance: usize,
    elem_allowance: usize,
    reject_unknown_fields: bool,
    _marker: core::marker::PhantomData<fn() -> V>,
}

impl<'a, V: LazyMessageView<'a>> Iterator for LazyRepeatedIter<'_, 'a, V> {
    type Item = Result<V, DecodeError>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|b| {
            decode_deferred(
                b,
                self.depth,
                self.allowance,
                self.elem_allowance,
                self.reject_unknown_fields,
            )
        })
    }

    #[inline]
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth(n).map(|b| {
            decode_deferred(
                b,
                self.depth,
                self.allowance,
                self.elem_allowance,
                self.reject_unknown_fields,
            )
        })
    }

    #[inline]
    fn count(self) -> usize {
        self.inner.count()
    }

    #[inline]
    fn last(mut self) -> Option<Self::Item> {
        self.next_back()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<'a, V: LazyMessageView<'a>> DoubleEndedIterator for LazyRepeatedIter<'_, 'a, V> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|b| {
            decode_deferred(
                b,
                self.depth,
                self.allowance,
                self.elem_allowance,
                self.reject_unknown_fields,
            )
        })
    }

    #[inline]
    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth_back(n).map(|b| {
            decode_deferred(
                b,
                self.depth,
                self.allowance,
                self.elem_allowance,
                self.reject_unknown_fields,
            )
        })
    }
}

impl<'a, V: LazyMessageView<'a>> ExactSizeIterator for LazyRepeatedIter<'_, 'a, V> {}

// Without the elements' bytes, which can hold `debug_redact` fields.
impl<V> core::fmt::Debug for LazyRepeatedIter<'_, '_, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LazyRepeatedIter")
            .field("len", &self.inner.len())
            .finish()
    }
}

impl<V> Clone for LazyRepeatedView<'_, V> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            elements: self.elements.clone(),
            depth: self.depth,
            allowance: self.allowance,
            elem_allowance: self.elem_allowance,
            reject_unknown_fields: self.reject_unknown_fields,
            _marker: core::marker::PhantomData,
        }
    }
}
impl<V> Default for LazyRepeatedView<'_, V> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}
impl<V> core::fmt::Debug for LazyRepeatedView<'_, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LazyRepeatedView")
            .field("len", &self.len())
            .finish()
    }
}

/// A borrowed view of a repeated field.
///
/// For scalar repeated fields, this is backed by a decoded `Vec` (scalars
/// can't be zero-copy because they require varint decoding). For string and
/// bytes repeated fields, elements borrow from the input buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepeatedView<'a, T> {
    elements: alloc::vec::Vec<T>,
    _marker: core::marker::PhantomData<&'a ()>,
}

impl<'a, T> RepeatedView<'a, T> {
    /// Create from a vec of decoded elements.
    pub fn new(elements: alloc::vec::Vec<T>) -> Self {
        Self {
            elements,
            _marker: core::marker::PhantomData,
        }
    }

    /// Returns the number of elements.
    pub fn len(&self) -> usize {
        self.elements.len()
    }

    /// Returns `true` if the repeated field contains no elements.
    pub fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    /// Append an element (used by generated `decode_view` code).
    #[doc(hidden)]
    pub fn push(&mut self, elem: T) {
        self.elements.push(elem);
    }

    /// Reserve capacity for at least `additional` more elements (used by
    /// generated `decode_view` code as a pre-allocation hint for packed
    /// repeated scalars). For varint elements the hint is an upper bound
    /// (every element occupies at least one byte on the wire); for fixed-
    /// size elements it is the exact remaining element count.
    #[doc(hidden)]
    pub fn reserve(&mut self, additional: usize) {
        self.elements.reserve(additional);
    }

    /// Mutable access to the backing vec (used by generated `decode_view`
    /// code to decode packed fixed-width payloads in one bulk call).
    #[doc(hidden)]
    pub fn as_mut_vec(&mut self) -> &mut alloc::vec::Vec<T> {
        &mut self.elements
    }

    /// Returns an iterator over the elements.
    pub fn iter(&self) -> core::slice::Iter<'_, T> {
        self.elements.iter()
    }
}

impl<'a, T> Default for RepeatedView<'a, T> {
    fn default() -> Self {
        Self {
            elements: alloc::vec::Vec::new(),
            _marker: core::marker::PhantomData,
        }
    }
}

impl<'a, T> core::ops::Deref for RepeatedView<'a, T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.elements
    }
}

impl<'a, T> IntoIterator for RepeatedView<'a, T> {
    type Item = T;
    type IntoIter = alloc::vec::IntoIter<T>;

    fn into_iter(self) -> Self::IntoIter {
        self.elements.into_iter()
    }
}

impl<'b, 'a, T> IntoIterator for &'b RepeatedView<'a, T> {
    type Item = &'b T;
    type IntoIter = core::slice::Iter<'b, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.elements.iter()
    }
}

impl<'a, T> From<alloc::vec::Vec<T>> for RepeatedView<'a, T> {
    fn from(elements: alloc::vec::Vec<T>) -> Self {
        Self::new(elements)
    }
}

impl<'a, T> FromIterator<T> for RepeatedView<'a, T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        Self::new(iter.into_iter().collect())
    }
}

/// A borrowed view of a map field.
///
/// Protobuf `map<K, V>` fields are encoded as repeated sub-messages, each
/// containing a key (field 1) and value (field 2). This type stores the
/// decoded entries in a `Vec<(K, V)>`, borrowing string and bytes keys/values
/// directly from the input buffer.
///
/// Lookup is O(n) linear scan, which is appropriate for the typically small
/// maps found in protobuf messages (metadata labels, headers, etc.).
/// If duplicate keys appear on the wire, [`get`](MapView::get) returns the
/// last occurrence (last-write-wins, per the protobuf spec). That rule is
/// about whole entries; *within* one entry, a repeated scalar key or value
/// also last-wins, while a repeated message value merges — the same as the
/// owned decoder.
///
/// For larger maps where O(1) lookup matters, collect into a `HashMap`:
///
/// ```ignore
/// use std::collections::HashMap;
/// let index: HashMap<&str, &str> = view.labels.into_iter().collect();
/// ```
///
/// Duplicate keys resolve last-write-wins in the collected map (matching
/// proto map semantics), since `HashMap::from_iter` keeps the last value.
///
/// # Allocation
///
/// Like [`RepeatedView`], the `Vec` backing store requires allocation.
/// The individual keys and values borrow from the input buffer where possible
/// (string keys as `&'a str`, bytes values as `&'a [u8]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapView<'a, K, V> {
    entries: alloc::vec::Vec<(K, V)>,
    _marker: core::marker::PhantomData<&'a ()>,
}

impl<'a, K, V> MapView<'a, K, V> {
    /// Construct from a `Vec` of entries, for [`ViewEncode`] use.
    ///
    /// Duplicate keys are kept and all encoded — valid protobuf wire data
    /// (decoders apply last-write-wins). Mirrors [`RepeatedView::new`].
    pub fn new(entries: alloc::vec::Vec<(K, V)>) -> Self {
        Self {
            entries,
            _marker: core::marker::PhantomData,
        }
    }

    /// Returns the number of entries (including duplicates).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if there are no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Append a key-value pair (used by generated `decode_view` code).
    #[doc(hidden)]
    pub fn push(&mut self, key: K, value: V) {
        self.entries.push((key, value));
    }

    /// Iterate over all entries in wire order.
    ///
    /// If duplicate keys exist, all occurrences are yielded.
    pub fn iter(&self) -> core::slice::Iter<'_, (K, V)> {
        self.entries.iter()
    }

    /// Iterate over all keys in wire order.
    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.entries.iter().map(|(k, _)| k)
    }

    /// Iterate over all values in wire order.
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.iter().map(|(_, v)| v)
    }

    /// Look up a value by key, returning the last occurrence (last-write-wins).
    ///
    /// Accepts any type that `K` can borrow as, so `map.get("key")` works
    /// when `K` is `&str`. O(n) scan.
    pub fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: core::borrow::Borrow<Q>,
        Q: PartialEq + ?Sized,
    {
        self.entries
            .iter()
            .rev()
            .find(|(k, _)| k.borrow() == key)
            .map(|(_, v)| v)
    }

    /// Returns `true` if an entry with the given key exists.
    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: core::borrow::Borrow<Q>,
        Q: PartialEq + ?Sized,
    {
        self.entries.iter().any(|(k, _)| k.borrow() == key)
    }

    /// Iterate over key-value pairs with duplicate keys removed.
    ///
    /// Each distinct key is yielded **exactly once, at the position of its
    /// last wire occurrence, carrying that occurrence's value** — i.e.
    /// last-write-wins, mirroring the merge semantics that an owned
    /// `HashMap` decode applies. Callers that need first-occurrence position
    /// should use [`iter`](Self::iter) and filter themselves.
    ///
    /// Used by the generated view `Serialize` impl: a JSON object cannot
    /// hold duplicate keys, but `MapView` preserves all wire entries
    /// (including malformed duplicates), so the JSON encode path must
    /// deduplicate.
    ///
    /// The work happens when this is called, not lazily: it sorts an index
    /// vector, `O(n log n)` over the wire-entry count regardless of how many
    /// entries are duplicates, allocating one `Vec<usize>`. Survivors are
    /// yielded in wire order. A map with at most one entry skips the sort.
    ///
    /// # Panics
    ///
    /// Only if `K`'s [`Ord`] is not a total order, in which case the
    /// underlying `sort_unstable_by` may panic.
    #[must_use = "the deduplication runs when this is called; dropping the iterator wastes it"]
    pub fn iter_unique(&self) -> impl ExactSizeIterator<Item = &(K, V)>
    where
        K: Ord,
    {
        let entries = &self.entries;
        last_occurrence_indices(entries)
            .into_iter()
            .map(move |i| &entries[i])
    }

    /// Count distinct map keys, matching `iter_unique().len()`.
    ///
    /// For small maps, a bounded scan avoids allocating a temporary vector.
    /// Larger maps sort key references once, without restoring wire order,
    /// which is only necessary when returning entries from `iter_unique`.
    /// If both the count and entries are needed, call `iter_unique` once
    /// and use the iterator's `len()`.
    ///
    /// # Panics
    ///
    /// As [`iter_unique`](Self::iter_unique).
    #[must_use]
    pub fn len_unique(&self) -> usize
    where
        K: Ord,
    {
        let entries = &self.entries;
        // Map fields with a handful of entries are common. A short scan
        // avoids the allocation and sorting overhead of the index vector.
        // Compare with Ord, as iter_unique does (not PartialEq).
        if entries.len() <= 6 {
            let mut count = 0;
            for (i, (key, _)) in entries.iter().enumerate() {
                if !entries[i + 1..]
                    .iter()
                    .any(|(later, _)| later.cmp(key).is_eq())
                {
                    count += 1;
                }
            }
            return count;
        }

        // Only a count is needed: sort borrowed keys instead of indices,
        // then drop equal neighbors. iter_unique must sort survivors back
        // into wire order, but this path has no such requirement.
        let mut keys: alloc::vec::Vec<&K> = entries.iter().map(|(key, _)| key).collect();
        keys.sort_unstable();
        keys.dedup_by(|a, b| (*a).cmp(*b).is_eq());
        keys.len()
    }
}

/// Indices of the last occurrence of each distinct key, in ascending index
/// order.
///
/// Sorting by `(key, index)` groups equal keys into contiguous runs whose
/// final element is the last wire occurrence, which is the one last-write-wins
/// keeps. Compacting those in place and re-sorting by index restores wire
/// order for the caller.
///
/// Sorting rather than hashing because `K` carries no `Hash` bound, `no_std`
/// builds have no `HashSet`, and these keys come off the wire — hashing them
/// with buffa's default `foldhash`, which does not advertise HashDoS
/// resistance, would trade a quadratic scan for a collision-flooding one.
fn last_occurrence_indices<K: Ord, V>(entries: &[(K, V)]) -> alloc::vec::Vec<usize> {
    let n = entries.len();
    if n <= 1 {
        // Nothing to deduplicate, and the common tiny-map case skips the sort.
        return (0..n).collect();
    }
    let mut order: alloc::vec::Vec<usize> = (0..n).collect();
    order.sort_unstable_by(|&a, &b| entries[a].0.cmp(&entries[b].0).then_with(|| a.cmp(&b)));
    let mut kept = 0usize;
    for r in 0..n {
        // `cmp` rather than `!=`, so grouping uses the same relation the sort did.
        let last_of_run = r + 1 == n || entries[order[r + 1]].0.cmp(&entries[order[r]].0).is_ne();
        if last_of_run {
            order[kept] = order[r];
            kept += 1;
        }
    }
    order.truncate(kept);
    order.sort_unstable();
    order
}

impl<'a, K, V> From<alloc::vec::Vec<(K, V)>> for MapView<'a, K, V> {
    fn from(entries: alloc::vec::Vec<(K, V)>) -> Self {
        Self::new(entries)
    }
}

/// Duplicate keys are kept and all encoded; see [`MapView::new`].
impl<'a, K, V> FromIterator<(K, V)> for MapView<'a, K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        Self::new(iter.into_iter().collect())
    }
}

impl<'a, K, V> Default for MapView<'a, K, V> {
    fn default() -> Self {
        Self {
            entries: alloc::vec::Vec::new(),
            _marker: core::marker::PhantomData,
        }
    }
}

impl<'b, 'a, K, V> IntoIterator for &'b MapView<'a, K, V> {
    type Item = &'b (K, V);
    type IntoIter = core::slice::Iter<'b, (K, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter()
    }
}

impl<'a, K, V> IntoIterator for MapView<'a, K, V> {
    type Item = (K, V);
    type IntoIter = alloc::vec::IntoIter<(K, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

/// One unknown-field wire record: either a span borrowed from the input
/// buffer, or synthetic bytes for a value with no borrowable source span.
#[derive(Clone, Debug)]
enum UnknownFieldsViewRecord<'a> {
    Borrowed(&'a [u8]),
    Owned(alloc::vec::Vec<u8>),
}

impl UnknownFieldsViewRecord<'_> {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Borrowed(span) => span,
            Self::Owned(bytes) => bytes,
        }
    }
}

/// A borrowed view of unknown fields.
///
/// Stores unknown fields as wire records rather than decoded values, enabling
/// zero-copy round-tripping for borrowable input spans. Borrowed spans may
/// hold **one or more consecutive** complete `(tag, value)` records: adjacent
/// unknown fields are coalesced into a single span, so a long run of unknown
/// fields costs one `Vec` slot rather than one per field. Synthetic records
/// cover cases where the view decoder must preserve a value that has no
/// borrowable source span.
/// Coalescing bounds the view's memory only — the decode-time
/// unknown-field allowance is still charged per field (see
/// [`push_record`](Self::push_record)).
#[derive(Clone, Default)]
pub struct UnknownFieldsView<'a> {
    // Boxed, so this type is one pointer wide and holds no inline heap owner.
    // Every generated view embeds one by value; with the records inline, the
    // view becomes an owning aggregate that the compiler moves with
    // out-of-line `memcpy` calls instead of inline vector stores, which costs
    // view-decode throughput on message-dense shapes even when no unknown
    // field is ever pushed. The allocation happens on the first push.
    state: Option<alloc::boxed::Box<UnknownFieldsState<'a>>>,
}

/// The records and replay accounting, allocated once a view turns out to
/// carry an unknown field.
#[derive(Clone, Default)]
struct UnknownFieldsState<'a> {
    /// Unknown wire records in decode order. Borrowed records may each hold
    /// one or more complete `(tag, value)` records; owned records are
    /// synthetic wire bytes for values that have no borrowable source span.
    records: alloc::vec::Vec<UnknownFieldsViewRecord<'a>>,
    /// The input-buffer tail starting at the first byte of the last span,
    /// kept so [`push_record`](Self::push_record) can extend that span over
    /// an adjacent record by re-slicing `last_tail` — never by widening the
    /// narrowed span reference, which would be provenance-unsound.
    last_tail: Option<&'a [u8]>,
    /// Total slots charged against the decode-time unknown-field allowance
    /// across every [`push_record`](Self::push_record) — exactly the number
    /// of `UnknownField`s [`to_owned`](Self::to_owned) re-materializes, so
    /// replay runs under precisely this budget and cannot exhaust it.
    to_owned_budget: usize,
    /// Deepest group nesting across all pushed records — the recursion
    /// depth [`to_owned`](Self::to_owned)'s replay needs, regardless of the
    /// (possibly larger) recursion limit the view was decoded under.
    to_owned_depth: u32,
    /// Set by [`push_raw`](Self::push_raw): the view holds spans that were
    /// never charged at decode time, so [`to_owned`](Self::to_owned) grants
    /// the default limits on top of the tracked budget and can fail.
    manual_spans: bool,
}

// Manual impl, without the bytes: a field that a newer schema marks
// `debug_redact` is unknown here. Generated views derive `Debug`, so they
// print this.
impl core::fmt::Debug for UnknownFieldsView<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("UnknownFieldsView")
            .field("encoded_len", &self.encoded_len())
            .finish_non_exhaustive()
    }
}

impl<'a> UnknownFieldsView<'a> {
    /// The state, created on first use.
    ///
    /// The `Some` test inlines and only the allocation is out of line, so a
    /// run of unknown records pays the branch once per record rather than a
    /// call: every push after the first finds the state already there.
    #[inline]
    fn state_mut(&mut self) -> &mut UnknownFieldsState<'a> {
        self.state.get_or_insert_with(Self::alloc_state)
    }

    /// Out of line: this runs once, when a message turns out to carry an
    /// unknown field at all.
    #[cold]
    fn alloc_state() -> alloc::boxed::Box<UnknownFieldsState<'a>> {
        alloc::boxed::Box::new(UnknownFieldsState {
            // Adjacent fields share a record, so most messages need only one.
            records: alloc::vec::Vec::with_capacity(1),
            ..Default::default()
        })
    }

    /// The records, or an empty slice when nothing was ever pushed.
    #[inline]
    fn records_slice(&self) -> &[UnknownFieldsViewRecord<'a>] {
        self.state.as_ref().map_or(&[], |st| st.records.as_slice())
    }

    /// Creates an empty view.
    pub fn new() -> Self {
        Self::default()
    }

    #[doc(hidden)]
    pub fn push_raw(&mut self, span: &'a [u8]) {
        let st = self.state_mut();
        st.records.push(UnknownFieldsViewRecord::Borrowed(span));
        // A manually pushed span has no known position in the input buffer,
        // so coalescing must not extend it — and it was never charged
        // against a decode allowance, so to_owned falls back to the default
        // limits for it.
        st.last_tail = None;
        st.manual_spans = true;
    }

    /// Record one unknown wire record of `span_len` bytes starting at the
    /// head of `tail`, where `tail` extends from the record's first byte to
    /// the end of the input buffer.
    ///
    /// Every record charges `ctx`'s unknown-field allowance with exactly the
    /// slots [`to_owned`](Self::to_owned) will re-materialize it into — one
    /// for the record's field plus, for group records, one per nested field.
    /// The charge total (and the deepest group nesting) is accumulated on
    /// the view as the conversion replay budget, so a view that decoded
    /// successfully always converts.
    ///
    /// If the record starts exactly where the previous one ended, the
    /// previous span is extended in place instead of pushing a new one —
    /// coalescing saves memory (no allocation, no `Vec` slot), not
    /// allowance.
    ///
    /// Marked `#[cold]`: every caller is an exceptional-value route — the
    /// unrecognized-field arm of a generated view merge, and the arms that
    /// preserve an unrecognized value of a closed enum (singular and map
    /// entry). None runs when the payload matches the schema, so the loop
    /// that inlines around them is laid out as though they never do.
    /// Decoding from a newer producer does take these routes, once per field
    /// it added, and pays for that choice.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::UnknownFieldLimitExceeded`] when the allowance
    /// is exhausted, or [`DecodeError::UnexpectedEof`] if `span_len` exceeds
    /// `tail`.
    #[doc(hidden)]
    #[cold]
    pub fn push_record(
        &mut self,
        tail: &'a [u8],
        span_len: usize,
        ctx: crate::DecodeContext<'_>,
    ) -> Result<(), crate::DecodeError> {
        if span_len > tail.len() {
            return Err(crate::DecodeError::UnexpectedEof);
        }
        let charge = crate::encoding::register_unknown_record(&tail[..span_len], ctx)?;
        self.push_borrowed_record(tail, span_len, charge.fields, charge.depth)
    }

    fn push_borrowed_record(
        &mut self,
        tail: &'a [u8],
        span_len: usize,
        fields: usize,
        depth: u32,
    ) -> Result<(), crate::DecodeError> {
        let st = self.state_mut();
        st.to_owned_budget = st
            .to_owned_budget
            .checked_add(fields)
            .ok_or(crate::DecodeError::MessageTooLarge)?;
        st.to_owned_depth = st.to_owned_depth.max(depth);
        if let (Some(UnknownFieldsViewRecord::Borrowed(last)), Some(prev_tail)) =
            (st.records.last_mut(), st.last_tail)
        {
            let prev_len = last.len();
            // Contiguous if the new record begins exactly one past the end
            // of the previous span. Both checks are plain pointer/length
            // comparisons; the extension below re-slices `prev_tail`, whose
            // provenance covers the combined range.
            let combined = prev_len
                .checked_add(span_len)
                .ok_or(crate::DecodeError::MessageTooLarge)?;
            if prev_tail.len() >= combined
                && core::ptr::eq(prev_tail[prev_len..].as_ptr(), tail.as_ptr())
            {
                *last = &prev_tail[..combined];
                return Ok(());
            }
        }
        st.records
            .push(UnknownFieldsViewRecord::Borrowed(&tail[..span_len]));
        st.last_tail = Some(tail);
        Ok(())
    }

    /// Preserve one unrecognized value of a closed enum as synthetic varint
    /// wire bytes.
    ///
    /// Marked `#[cold]`: the sole caller is the per-element route for a closed
    /// enum whose wire value names no variant — reached from a *recognized*
    /// field, including inside a packed element loop, so it can run more than
    /// once per message against a newer producer's data. It builds a `Vec` per
    /// value regardless, which dwarfs what the size-optimized body this
    /// attribute asks for costs.
    #[doc(hidden)]
    #[cold]
    pub fn push_varint(
        &mut self,
        field_number: u32,
        value: u64,
        ctx: crate::DecodeContext<'_>,
    ) -> Result<(), crate::DecodeError> {
        use crate::encoding::{encode_varint, Tag, WireType};

        ctx.register_unknown_field()?;
        let st = self.state_mut();
        st.to_owned_budget = st.to_owned_budget.saturating_add(1);

        let mut bytes = alloc::vec::Vec::new();
        Tag::new(field_number, WireType::Varint).encode(&mut bytes);
        encode_varint(value, &mut bytes);
        st.records.push(UnknownFieldsViewRecord::Owned(bytes));
        // Synthetic bytes have no position in the input buffer, so a later
        // borrowed record must start a fresh span.
        st.last_tail = None;
        Ok(())
    }

    /// Returns `true` if no unknown fields were recorded.
    pub fn is_empty(&self) -> bool {
        self.records_slice().is_empty()
    }

    /// Total byte length of all unknown field data.
    pub fn encoded_len(&self) -> usize {
        self.records_slice()
            .iter()
            .map(|record| record.as_slice().len())
            .sum()
    }

    /// Write all unknown-field bytes in decode order. Each record holds one
    /// or more complete `(tag, value)` records, so concatenating them
    /// produces a valid encoding.
    pub fn write_to(&self, buf: &mut impl EncodeSink) {
        for record in self.records_slice() {
            buf.put_slice(record.as_slice());
        }
    }

    /// Convert to an owned [`UnknownFields`](crate::UnknownFields) by parsing all stored wire records.
    ///
    /// Each record holds one or more consecutive (tag + value) records as
    /// they should be re-emitted. Parsing uses
    /// [`crate::encoding::decode_unknown_field`] under exactly the budget
    /// [`push_record`](Self::push_record) and [`push_varint`](Self::push_varint)
    /// charged at decode time — the same field count and group-nesting depth —
    /// so replay cannot exhaust either. Views holding manually pushed spans
    /// (via [`push_raw`](Self::push_raw)) additionally get
    /// [`DEFAULT_UNKNOWN_FIELD_LIMIT`](crate::DEFAULT_UNKNOWN_FIELD_LIMIT)
    /// slots and the full [`RECURSION_LIMIT`](crate::RECURSION_LIMIT), since
    /// those spans were never charged.
    /// A coalesced borrowed span re-materializes one owned `UnknownField` per
    /// wire record, so this conversion is where a long run of unknown fields
    /// actually allocates.
    ///
    /// # Errors
    ///
    /// Returns `Err` if a stored record is malformed or exceeds the replay
    /// budget. Neither can occur when the view was produced by wire decoding
    /// — every borrowed record was parsed off the wire, and the budget equals
    /// what decoding charged — so any such view converts successfully. Only
    /// views holding [`push_raw`](Self::push_raw) spans can fail here.
    pub fn to_owned(&self) -> Result<crate::UnknownFields, crate::DecodeError> {
        use crate::encoding::{decode_unknown_field, Tag};

        let Some(state) = self.state.as_deref() else {
            return Ok(crate::UnknownFields::new());
        };
        let (budget, depth) = if state.manual_spans {
            (
                state
                    .to_owned_budget
                    .saturating_add(crate::DEFAULT_UNKNOWN_FIELD_LIMIT),
                state.to_owned_depth.max(crate::RECURSION_LIMIT),
            )
        } else {
            (state.to_owned_budget, state.to_owned_depth)
        };
        let limit = core::cell::Cell::new(budget);
        let ctx = crate::DecodeContext::new(depth, &limit);
        // The budget is at least the number of fields. `Vec` would make room
        // for four even if there are fewer.
        let mut out = crate::UnknownFields::with_capacity(budget.min(4));
        for record in &state.records {
            let mut cur = record.as_slice();
            while !cur.is_empty() {
                let tag = Tag::decode(&mut cur)?;
                let field = decode_unknown_field(tag, &mut cur, ctx)?;
                out.push(field);
            }
        }
        Ok(out)
    }
}

/// An owned, `'static` container for a decoded message view.
///
/// `OwnedView` holds a [`Bytes`] buffer alongside the decoded view, ensuring
/// the view's borrows remain valid for the container's lifetime. The inner
/// view is reached through [`reborrow()`](OwnedView::reborrow), which returns
/// it with a lifetime tied to `&self`.
///
/// This type is `Send + Sync + 'static`, making it suitable for use across
/// async boundaries, in tower services, and anywhere a `'static` bound is
/// required.
///
/// # When to use
///
/// Use `OwnedView` when you need a zero-copy view that outlives the scope
/// where the buffer was received — for example, in an RPC handler where the
/// framework requires `'static` types:
///
/// ```rust,ignore
/// use buffa::view::OwnedView;
/// use bytes::Bytes;
///
/// let bytes: Bytes = receive_request_body().await;
/// let view = OwnedView::<PersonView>::decode(bytes)?;
///
/// // Field access through reborrow — the borrow is tied to `view`.
/// let person = view.reborrow();
/// println!("name: {}", person.name);
/// println!("id: {}", person.id);
///
/// // Convert to owned if you need to store or mutate — infallible, since
/// // an OwnedView always holds a wire-decoded view.
/// let owned: Person = view.to_owned_message();
/// ```
///
/// Generated code additionally provides a per-message `FooOwnedView` wrapper
/// around `OwnedView<FooView<'static>>` with per-field accessor methods
/// (`owned.name()`, `owned.id()`, …), so most handler code never touches
/// `OwnedView` or `reborrow` directly.
///
/// For scoped access where the buffer's lifetime is known, use
/// [`MessageView::decode_view`] directly — it has zero overhead beyond the
/// decode itself.
///
/// # Why field access goes through `reborrow`
///
/// `OwnedView` stores `V = FooView<'static>`: the view's borrows really point
/// into `self`'s [`Bytes`] buffer, and the `'static` is a synthetic lifetime
/// established by the constructor. Exposing `&V` directly (for example via a
/// `Deref` impl) would let borrowed fields *appear* `'static` to the
/// compiler and escape the `OwnedView`'s scope, dangling once it drops.
/// [`reborrow()`](OwnedView::reborrow) narrows the synthetic `'static` down
/// to the `OwnedView`'s real lifetime, so the borrow checker enforces the
/// actual validity of every field borrow:
///
/// ```no_run
/// # use buffa::view::OwnedView;
/// # use buffa::__doctest_fixtures::PersonView;
/// // Inline reads: reborrow once, then use plain field access.
/// fn log(owned: &OwnedView<PersonView<'static>>) {
///     let person = owned.reborrow();
///     println!("{}", person.name);
/// }
///
/// // Returning a borrowed field: the result is tied to the OwnedView.
/// fn name<'a>(owned: &'a OwnedView<PersonView<'static>>) -> &'a str {
///     owned.reborrow().name  // &'a str tied to the OwnedView's lifetime
/// }
/// ```
///
/// View fields are not reachable directly on the handle — this fails to
/// compile rather than handing out a `'static` borrow into the buffer:
///
/// ```compile_fail,E0609
/// # use buffa::view::OwnedView;
/// # use buffa::__doctest_fixtures::PersonView;
/// fn field(owned: &OwnedView<PersonView<'static>>) -> &'static str {
///     owned.name // error[E0609]: no field `name` on type `&OwnedView<...>`
/// }
/// ```
///
/// # Safety
///
/// Internally, `OwnedView` extends the view's lifetime to `'static` via
/// `transmute` in its constructors. This is sound because:
///
/// 1. [`Bytes`] is reference-counted — its heap data pointer is stable across
///    moves. The view's borrows always point into valid memory.
/// 2. [`Bytes`] is immutable — the underlying data cannot be modified while
///    borrowed.
/// 3. The view is declared before the buffer, and the compiler's drop glue
///    drops fields in declaration order, so the view is always gone before
///    the buffer it borrows from is released — on a normal drop and during
///    an unwind; [`into_bytes`](OwnedView::into_bytes) drops it explicitly
///    before handing the buffer back.
/// 4. The view is stored in a private `MaybeDangling` wrapper (an in-tree
///    stand-in for RFC 3336), which tells the aliasing model that its forged
///    `'static` borrows carry no validity guarantees of their own while an
///    `OwnedView` is moved around by value.
/// 5. Every constructor requires `V: `[`ViewLifetimeParametric`], the
///    `unsafe` marker asserting that no impl on `V` can let a borrow of the
///    forged-`'static` buffer outlive the view (its `# Safety` section is
///    the contract). `Debug`, `PartialEq`, `Serialize` and
///    [`to_owned_message`](OwnedView::to_owned_message) additionally go
///    through [`reborrow`](OwnedView::reborrow), so `V`'s own impls are
///    only ever invoked on a `V::Reborrowed<'b>` with the real lifetime.
///
/// [`reborrow`](OwnedView::reborrow) is a plain Rust subtype coercion (no
/// `unsafe`, no pointer cast): the [`ViewReborrow`] trait method coerces
/// `&'b FooView<'static>` into `&'b FooView<'b>` via standard lifetime
/// variance for covariant view types. See [`ViewReborrow`]'s docs for the
/// soundness argument.
pub struct OwnedView<V> {
    // INVARIANT: `view` borrows from `bytes`. FIELD ORDER IS LOAD-BEARING:
    // drop glue runs in declaration order, so `view` must stay declared
    // before `bytes` for the view to be dropped while its buffer is still
    // alive. There is deliberately no `Drop` impl on `OwnedView` — with one,
    // `into_bytes` could not move `bytes` out, and a panic in `V::drop`
    // could unwind into it and drop the view a second time (#377).
    //
    // CONSTRUCTORS: any constructor added here MUST ensure the view's
    // borrows point into `self.bytes` (not into caller-owned memory), and
    // MUST carry `where V: ViewLifetimeParametric` — every way to obtain an
    // `OwnedView<V>` from a buffer goes through that bound, so no
    // `OwnedView<V>` can exist for a `V` that has not asserted the contract.
    // (The bound sits on each constructor rather than on the impl block so
    // that a missing impl reports E0277 with the trait's `on_unimplemented`
    // notes, rather than E0599, which suppresses them.)
    // The auto-`Send`/`Sync` derivation is only sound under the first
    // invariant — there is no longer a `V: 'static` bound on `Send` to act
    // as a second gate. See the comment block above `send_sync_assertions`
    // below.
    view: MaybeDangling<V>,
    bytes: Bytes,
}

/// An in-tree stand-in for the `MaybeDangling<T>` proposed in [RFC 3336],
/// modelled on `yoke`'s `KindaSortaDangling` (minus the `into_inner` and
/// `DerefMut` this crate has no caller for).
///
/// The view inside an [`OwnedView`] carries `&'static` borrows that really
/// point into the sibling `Bytes` buffer. Storing it behind a
/// [`MaybeUninit`](core::mem::MaybeUninit) tells the aliasing model that the
/// value has no memory-dependent validity properties (`dereferenceable`,
/// `noalias`) of its own. Without the wrapper, Miri's field retagging puts a
/// protector on each forged `&'static` whenever an `OwnedView` is passed by
/// value, and freeing the buffer inside that call — a plain `drop(owned)` in
/// the callee, or the unwind path of [`OwnedView::into_bytes`] — is reported
/// as undefined behaviour. [icu4x #3696] is the `yoke` test case for exactly
/// this.
///
/// Once RFC 3336 lands this can become the standard library type.
///
/// [RFC 3336]: https://github.com/rust-lang/rfcs/pull/3336
/// [icu4x #3696]: https://github.com/unicode-org/icu4x/issues/3696
#[repr(transparent)]
struct MaybeDangling<T> {
    /// INVARIANT: always holds an initialized `T`. Its drop glue runs from
    /// [`Drop::drop`] below rather than from `MaybeUninit` (which has none),
    /// so nothing may treat `inner` as initialized after that point — and
    /// nothing does, because the only code that runs afterwards is the
    /// empty drop glue of `MaybeUninit`.
    inner: core::mem::MaybeUninit<T>,
}

impl<T> MaybeDangling<T> {
    #[inline]
    const fn new(value: T) -> Self {
        Self {
            inner: core::mem::MaybeUninit::new(value),
        }
    }
}

impl<T> core::ops::Deref for MaybeDangling<T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: `inner` is initialized (the type invariant); `deref` is
        // never reachable once `Drop::drop` has run.
        unsafe { self.inner.assume_init_ref() }
    }
}

impl<T> Drop for MaybeDangling<T> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: `inner` is initialized (the type invariant) and is dropped
        // exactly once here — `MaybeUninit` has no drop glue, so nothing runs
        // it again afterwards. `drop_in_place` rather than
        // `assume_init_read` so the `T` is never moved into an unwrapped
        // local, which would reassert the validity properties this wrapper
        // exists to suppress.
        unsafe { self.inner.as_mut_ptr().drop_in_place() }
    }
}

/// Panic path for [`OwnedView::to_owned_message`], hoisted out of the
/// generic method so the format machinery is emitted once rather than per
/// monomorphization — the branch is unreachable for generated view types.
#[cold]
#[inline(never)]
fn convert_contract_violated(e: DecodeError) -> ! {
    panic!(
        "OwnedView conversion failed ({e:?}): the wrapped MessageView \
         impl violates the wire-decode => convert contract"
    )
}

// Every constructor carries `where V: ViewLifetimeParametric` individually
// rather than on this impl block: a bound on the block makes a missing impl
// surface as E0599 ("function exists but its trait bounds were not
// satisfied"), which suppresses the trait's `on_unimplemented` notes; a
// per-fn where-clause reports E0277 with them. Any constructor added here
// MUST carry the same clause.
impl<V> OwnedView<V>
where
    V: MessageView<'static>,
{
    /// Decode a view from a [`Bytes`] buffer.
    ///
    /// The view borrows directly from the buffer's data. Because [`Bytes`] is
    /// reference-counted and its data pointer is stable across moves, the
    /// view's borrows remain valid for the lifetime of this `OwnedView`.
    /// This method does not enforce an input-size cap; use
    /// [`decode_with_options`](Self::decode_with_options) when one is required.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] if the buffer contains invalid protobuf data or
    /// exceeds a default recursion, unknown-field, or element-memory limit.
    pub fn decode(bytes: Bytes) -> Result<Self, DecodeError>
    where
        V: ViewLifetimeParametric,
    {
        // SAFETY: `Bytes` is StableDeref — its heap data never moves or is
        // freed while we hold the `Bytes` value. We hold it in `self.bytes`,
        // and declaration-order drop glue (`OwnedView` has no `Drop` impl)
        // guarantees `view` drops first. The forged `'static` is only ever
        // observed by `V`, whose `ViewLifetimeParametric` impl asserts that
        // no borrow of `slice` escapes the returned view.
        let view = unsafe {
            let slice: &'static [u8] = core::mem::transmute::<&[u8], &'static [u8]>(&bytes);
            V::decode_view(slice)?
        };
        Ok(Self {
            view: MaybeDangling::new(view),
            bytes,
        })
    }

    /// Decode a view with custom [`DecodeOptions`](crate::DecodeOptions)
    /// (recursion limit, max message size, unknown-field limit, and
    /// element-memory limit).
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] if the buffer is invalid or exceeds the
    /// configured limits.
    pub fn decode_with_options(
        bytes: Bytes,
        opts: &crate::DecodeOptions,
    ) -> Result<Self, DecodeError>
    where
        V: ViewLifetimeParametric,
    {
        // SAFETY: Same invariants as `decode` — see above.
        let view = unsafe {
            let slice: &'static [u8] = core::mem::transmute::<&[u8], &'static [u8]>(&bytes);
            opts.decode_view::<V>(slice)?
        };
        Ok(Self {
            view: MaybeDangling::new(view),
            bytes,
        })
    }

    /// Create an `OwnedView` from an owned message by encoding then decoding.
    ///
    /// This performs a full **encode → decode** round-trip: the message is
    /// serialized to protobuf bytes, then a zero-copy view is decoded from
    /// those bytes. This is useful when the original wire bytes are not
    /// available (e.g., after JSON deserialization or programmatic construction),
    /// but note the cost: one allocation + O(n) encode + O(n) decode. The
    /// element-memory limit does not apply to this decode.
    ///
    /// For the common case where you already have wire bytes, prefer
    /// [`decode`](Self::decode) instead.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::MessageTooLarge`] if the message's encoded
    /// size exceeds the 2 GiB protobuf limit
    /// ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)), or another
    /// [`DecodeError`] if the re-encoded bytes are somehow invalid (should
    /// not happen for well-formed messages).
    pub fn from_owned(msg: &V::Owned) -> Result<Self, DecodeError>
    where
        V: ViewLifetimeParametric,
    {
        let bytes = Bytes::from(
            msg.try_encode_to_vec()
                .map_err(|_| DecodeError::MessageTooLarge)?,
        );
        // The owned elements already exist, so their memory is not limited here.
        Self::decode_with_options(
            bytes,
            &crate::DecodeOptions::new().with_element_memory_limit(usize::MAX),
        )
    }

    /// Create an `OwnedView` from a buffer and a pre-decoded view.
    ///
    /// This avoids re-decoding when you already hold a decoded view and want
    /// to wrap it for `'static` use.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `view` was produced by **wire-decoding**
    /// `bytes` (or a sub-slice that `bytes` fully contains) — e.g. via
    /// [`MessageView::decode_view`]. This guarantees both that all borrows
    /// in `view` point into the data region of `bytes` (violating that
    /// causes undefined behavior — dangling references) and that
    /// [`to_owned_message`](Self::to_owned_message)'s infallible-conversion
    /// contract holds (a manually assembled view merely borrowing from
    /// `bytes` satisfies the borrow requirement but can make conversion
    /// panic).
    pub unsafe fn from_parts(bytes: Bytes, view: V) -> Self
    where
        V: ViewLifetimeParametric,
    {
        Self {
            view: MaybeDangling::new(view),
            bytes,
        }
    }
}

impl<V> OwnedView<V> {
    /// Get a reference to the underlying bytes buffer.
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    /// Consume the `OwnedView`, returning the underlying [`Bytes`] buffer.
    ///
    /// The view is dropped before the buffer is returned.
    ///
    /// # Panics
    ///
    /// Propagates a panic from `V`'s destructor; the buffer is then released
    /// by the unwind instead of being returned.
    pub fn into_bytes(self) -> Bytes {
        // Destructuring is only legal because `OwnedView` has no `Drop` impl
        // of its own. Moving the `Bytes` handle out first is fine: the heap
        // data the view borrows stays put (`Bytes` is `StableDeref`), and
        // the local keeps it alive. Dropping the view explicitly before
        // `bytes` moves into the return slot keeps the buffer a plain local
        // while `V::drop` runs: if that panics, the unwind frees `bytes` (a
        // value already in the return slot would be leaked instead), and
        // `view` has been moved into `drop`, so nothing can drop it twice.
        let Self { view, bytes } = self;
        drop(view);
        bytes
    }
}

// The accessors that reach `V` need only `ViewReborrow` — a supertrait of
// `ViewLifetimeParametric`, so every constructible `OwnedView<V>` has it, and
// generic code holding a handle can call them under that one bound.
impl<V> OwnedView<V>
where
    V: ViewReborrow,
{
    /// Convert the view to the corresponding owned message type.
    ///
    /// `bytes::Bytes`-typed fields are produced via [`Bytes::slice_ref`]
    /// into the retained buffer (zero-copy); other borrowed fields are
    /// allocated and copied.
    ///
    /// Infallible: every `OwnedView` constructor wire-decodes its view
    /// ([`decode`](Self::decode), [`decode_with_options`](Self::decode_with_options),
    /// [`from_owned`](Self::from_owned)) or requires wire-decode provenance
    /// as part of its safety contract ([`from_parts`](Self::from_parts)),
    /// and a view produced by wire decoding always converts (see
    /// [`MessageView::to_owned_message`]).
    ///
    /// # Panics
    ///
    /// Panics if `V`'s [`MessageView`] implementation violates the
    /// wire-decode ⇒ convert contract. Generated view types cannot trigger
    /// this; only a buggy hand-written impl (or a
    /// [`from_parts`](Self::from_parts) view that breaches its safety
    /// contract) can.
    #[must_use]
    pub fn to_owned_message(&self) -> V::Owned {
        V::reborrow(&self.view)
            .to_owned_from_source(Some(&self.bytes))
            .unwrap_or_else(|e| convert_contract_violated(e))
    }

    /// Reborrow the view with a lifetime tied to `&'b self`.
    ///
    /// `OwnedView<V>` stores `V` with a `'static` lifetime — the actual borrows
    /// point into `self`'s internal [`Bytes`] buffer and are only valid while
    /// `self` is alive. `reborrow` makes that real lifetime visible to the borrow
    /// checker: the returned `&'b V::Reborrowed<'b>` cannot outlive `&'b self`.
    ///
    /// # Example
    ///
    /// ```no_run
    /// # use buffa::view::OwnedView;
    /// # use buffa::__doctest_fixtures::PersonView;
    /// fn handler<'a>(req: &'a OwnedView<PersonView<'static>>) -> &'a str {
    ///     // The explicit annotation is for emphasis; inference works without it.
    ///     // If you need to name the lifetime, store the reborrow in a `let` first.
    ///     let req_view: &PersonView<'a> = req.reborrow();
    ///     req_view.name  // zero-copy from the OwnedView's buffer
    /// }
    /// ```
    ///
    /// The returned reference is tied to `&'b self` — the borrow checker
    /// prevents the reborrowed view from outliving the `OwnedView`:
    ///
    /// ```compile_fail,E0597
    /// # use buffa::view::OwnedView;
    /// # use buffa::__doctest_fixtures::PersonView;
    /// let name: &str;
    /// {
    ///     // SAFETY: empty Bytes, no borrows — safe to construct directly.
    ///     let owned = unsafe {
    ///         OwnedView::<PersonView<'static>>::from_parts(
    ///             ::buffa::bytes::Bytes::new(),
    ///             PersonView::default(),
    ///         )
    ///     };
    ///     name = owned.reborrow().name; // error[E0597]: `owned` does not live long enough
    /// }
    /// println!("{name}"); // name is dangling — borrow checker rejects this
    /// ```
    ///
    /// # How it works
    ///
    /// The trait method [`ViewReborrow::reborrow`] is a plain Rust subtype
    /// coercion: `&'b V` (where `V = FooView<'static>`) flows into the
    /// return slot `&'b V::Reborrowed<'b>` (= `&'b FooView<'b>`). Variance
    /// makes this safe — covariant view types narrow `'static` down to
    /// `'b` automatically. No `unsafe`, no pointer cast, no layout
    /// assertions. `OwnedView`'s own invariant (every borrow in `view`
    /// points into `self.bytes`, established by `decode` or upheld by the
    /// `unsafe from_parts` caller) guarantees the pointed-to data lives
    /// at least as long as `'b`.
    #[must_use = "reborrow returns a tied-lifetime view; discarding it is a no-op"]
    pub fn reborrow<'b>(&'b self) -> &'b V::Reborrowed<'b> {
        V::reborrow(&self.view)
    }
}

// Deliberately NO `Deref<Target = V>` impl: `V` is `FooView<'static>`, so a
// `&V` return would expose the synthetic `'static` on every borrowed field
// and let it escape the OwnedView's scope (dangling once the buffer drops).
// All access goes through `reborrow()`, which ties the borrow to `&self`.

// `Debug`, `PartialEq`, `Eq` and `Serialize` delegate through
// `ViewReborrow::reborrow` rather than to `V`'s own impl: the `'static`-typed
// `V` reaches no impl other than `ViewReborrow::reborrow` (whose canonical
// body returns `this` and retains nothing), and the
// bounds on `V::Reborrowed<'b>` mechanically require those impls to be
// parametric in it (`impl<'a> Debug for FooView<'a>`), which is the shape
// codegen emits. This is defence in depth behind the `ViewLifetimeParametric`
// contract on `V`. `Clone` and `Drop` are the exceptions — `Clone` must
// produce another `V`, and `Drop` runs on the stored value — so they invoke
// `V`'s own impls on the `'static`-typed value and rely on the contract
// alone (`Drop` structurally so: Rust forbids a lifetime-specialised `Drop`
// impl, so `V`'s destructor is parametric whether or not `V` is marked).
// `Clone` carries the marker bound anyway, so that it cannot mint an
// `OwnedView<V>` for an unmarked `V` even in principle. `Debug` needs no
// `for<'b>` clause because the `Reborrowed` GAT carries the bound.
impl<V> core::fmt::Debug for OwnedView<V>
where
    V: ViewReborrow,
{
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        V::reborrow(&self.view).fmt(f)
    }
}

impl<V> Clone for OwnedView<V>
where
    V: Clone + ViewLifetimeParametric,
{
    fn clone(&self) -> Self {
        // SAFETY: `Bytes::clone()` is a refcount bump — both the original and
        // the clone share the same backing heap allocation. The cloned view's
        // `'static` references remain valid because they point into data that
        // is now kept alive by the cloned `Bytes` handle. This would be
        // unsound if `Bytes::clone()` performed a deep copy to a new address.
        Self {
            view: MaybeDangling::new((*self.view).clone()),
            bytes: self.bytes.clone(),
        }
    }
}

impl<V> PartialEq for OwnedView<V>
where
    V: ViewReborrow,
    for<'b> V::Reborrowed<'b>: PartialEq,
{
    fn eq(&self, other: &Self) -> bool {
        V::reborrow(&self.view) == V::reborrow(&other.view)
    }
}

impl<V> Eq for OwnedView<V>
where
    V: ViewReborrow,
    for<'b> V::Reborrowed<'b>: Eq,
{
}

/// Serialize an `OwnedView<V>` by delegating to the inner view's `Serialize`
/// impl.
///
/// Equivalent to serializing `owned_view.reborrow()` directly, so
/// `serde_json::to_string(&owned_view)` works on the handle itself. When
/// `V` is a buffa-generated view with `generate_json` enabled, this produces
/// protobuf JSON; the impl itself just forwards to whatever `V::serialize`
/// does.
///
/// Only available when the `json` feature is enabled.
#[cfg(feature = "json")]
impl<V> ::serde::Serialize for OwnedView<V>
where
    V: ViewReborrow,
    for<'b> V::Reborrowed<'b>: ::serde::Serialize,
{
    fn serialize<S: ::serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        ::serde::Serialize::serialize(V::reborrow(&self.view), s)
    }
}

// `OwnedView<V>` is auto-`Send`/`Sync` when `V` is — `MaybeDangling<V>` (a
// `MaybeUninit<V>`) and `Bytes` both forward auto-traits. No manual
// `unsafe impl` is needed, and adding one with a `V: 'static` bound is
// actively harmful: it is precisely what triggers E0477 when `async fn` is
// used in a trait impl against an RPITIT `+ Send` return type
// (rust-lang/rust#128095). The RPITIT desugaring introduces a fresh lifetime
// for the `'static` in `FooView<'static>`, and then cannot prove that fresh
// lifetime satisfies `'static` to discharge the manual impl's bound.
//
// The bound was defensive — intended to prevent `OwnedView<FooView<'short>>`
// from being `Send` when the view borrows from something outside `self.bytes`.
// But that type is already unconstructible: every constructor is gated on
// `V: MessageView<'static> + ViewLifetimeParametric`, and the fields are private.
// The short-lifetime case the bound guards against cannot exist in safe
// code.
//
// Auto-trait soundness: `Bytes` is `Send + Sync`. The view's `&'static [u8]`
// borrows point into `Bytes`'s heap allocation, which is immutable,
// `StableDeref`, and moves with the struct. Sending the whole pair to another
// thread preserves the invariant. The `'static` in `V` being a lie is about
// *where* the reference points, not about thread safety.
#[cfg(test)]
mod send_sync_assertions {
    use super::*;
    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}

    // Any `V: Send + Sync` suffices — generated `FooView<'static>` types are
    // auto-`Send + Sync` via their `&'static str` / `&'static [u8]` fields.
    #[allow(dead_code)]
    fn owned_view_is_send_sync<V: Send + Sync>() {
        assert_send::<OwnedView<V>>();
        assert_sync::<OwnedView<V>>();
    }

    // `OwnedView<FooView<'static>>` must keep coercing to
    // `OwnedView<FooView<'a>>`: `MaybeUninit<V>` is covariant in `V` like the
    // `ManuallyDrop<V>` it replaced, but that is a derived property of the
    // union, not a documented guarantee, so pin it here.
    #[allow(dead_code)]
    fn owned_view_is_covariant<'a>(
        v: OwnedView<super::tests::TinyView<'static>>,
    ) -> OwnedView<super::tests::TinyView<'a>> {
        v
    }

    // Concrete-type regression: `TinyView` is declared in the `tests` module
    // below and has the same shape as generated view types (one `&'a str`).
    #[allow(dead_code)]
    fn owned_tiny_view_is_send_sync() {
        assert_send::<OwnedView<super::tests::TinyView<'static>>>();
        assert_sync::<OwnedView<super::tests::TinyView<'static>>>();
    }

    // `ViewReborrow::Reborrowed<'b>` must also be Send + Sync so that a
    // reborrowed view can be passed across threads (e.g. into a Tokio task).
    #[allow(dead_code)]
    fn reborrowed_view_is_send_sync<V>()
    where
        V: ViewReborrow + Send + Sync,
        for<'b> V::Reborrowed<'b>: Send + Sync,
    {
        assert_send::<OwnedView<V>>();
        assert_sync::<OwnedView<V>>();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn unknown_map_records_use_one_storage_slot_and_replay_owned_unknowns() {
        let wire = &[0x1a, 4, 0x10, 99, 0x10, 98][..];
        let mut fields = UnknownFieldsView::new();
        let allowance = core::cell::Cell::new(1);
        fields
            .push_record(wire, wire.len(), crate::DecodeContext::new(8, &allowance))
            .unwrap();
        assert_eq!(allowance.get(), 0);
        let owned = fields.to_owned().unwrap();
        assert_eq!(owned.iter().count(), 1);
        assert_eq!(owned.iter().next().unwrap().number, 3);
        for (wire, length) in [
            (&[0x80][..], 1),
            (&[0x1a, 2, 0x10][..], 3),
            (&[0x1a, 0][..], 3),
        ] {
            let allowance = core::cell::Cell::new(8);
            assert!(UnknownFieldsView::new()
                .push_record(wire, length, crate::DecodeContext::new(8, &allowance))
                .is_err());
        }
    }

    use super::*;

    // ── MessageFieldView ─────────────────────────────────────────────────

    #[test]
    fn message_field_view_default_is_unset() {
        let v: MessageFieldView<i32> = MessageFieldView::default();
        assert!(v.is_unset());
        assert!(!v.is_set());
        assert_eq!(v.as_option(), None);
    }

    #[test]
    fn message_field_view_set_value() {
        let v = MessageFieldView::set(42);
        assert!(v.is_set());
        assert!(!v.is_unset());
        assert_eq!(v.as_option(), Some(&42));
    }

    #[test]
    fn message_field_view_with_non_copy_type() {
        let v = MessageFieldView::set(alloc::string::String::from("hello"));
        assert!(v.is_set());
        assert_eq!(v.as_option().map(|s| s.as_str()), Some("hello"));

        let unset: MessageFieldView<alloc::string::String> = MessageFieldView::unset();
        assert!(unset.is_unset());
        assert_eq!(unset.as_option(), None);
    }

    // ── MessageFieldView Deref ─────────────────────────────────────────

    /// A trivial view type for testing MessageFieldView Deref.
    #[derive(Clone, Debug, Default, PartialEq)]
    pub(super) struct TinyView<'a> {
        pub value: &'a str,
    }

    // Via the exported macro, which doubles as its unit test (hygiene and
    // `$crate` path resolution).
    crate::impl_default_view_instance!(TinyView);

    #[test]
    fn impl_default_view_instance_macro_returns_singleton() {
        let a: &TinyView<'_> = TinyView::default_view_instance();
        let b: &TinyView<'_> = TinyView::default_view_instance();
        assert!(core::ptr::eq(a, b), "singleton must be a single allocation");
        assert_eq!(a, &TinyView::default());
    }

    #[test]
    fn message_field_view_deref_set() {
        let v = MessageFieldView::set(TinyView { value: "hello" });
        // Deref gives access to the inner view
        assert_eq!(v.value, "hello");
    }

    #[test]
    fn message_field_view_deref_unset_returns_default() {
        let v: MessageFieldView<TinyView<'_>> = MessageFieldView::unset();
        // Deref transparently returns the default instance
        assert_eq!(v.value, "");
    }

    #[test]
    fn message_field_view_deref_chained_access() {
        // Simulates accessing a nested field through an unset sub-message
        let v: MessageFieldView<TinyView<'_>> = MessageFieldView::unset();
        let len = v.value.len();
        assert_eq!(len, 0);
    }

    // ── MessageFieldView PartialEq (presence-aware) ────────────────────

    #[test]
    fn message_field_view_equality() {
        // None = Unset, Some(s) = Set(TinyView { value: s }).
        // TinyView::default() has value == "", so Some("") encodes Set(default).
        fn mk(c: Option<&str>) -> MessageFieldView<TinyView<'_>> {
            match c {
                None => MessageFieldView::unset(),
                Some(v) => MessageFieldView::set(TinyView { value: v }),
            }
        }

        #[rustfmt::skip]
        let cases: &[(Option<&str>, Option<&str>, bool)] = &[
            // Presence is part of the value, matching MessageField::PartialEq
            // on the owned side: Set(default) is on the wire, Unset is not.
            (None,      None,        true ),  // Unset == Unset
            (None,      Some(""),    false),  // Unset != Set(default)
            (Some(""),  None,        false),  // Set(default) != Unset (symmetric)
            (Some(""),  Some(""),    true ),  // Set(default) == Set(default)
            (None,      Some("x"),   false),  // Unset != Set(nondefault)
            (Some("x"), None,        false),  // Set(nondefault) != Unset (symmetric)
            (Some("x"), Some("x"),   true ),  // Set == Set (same)
            (Some("x"), Some("y"),   false),  // Set != Set (different)
        ];

        for &(l, r, expect) in cases {
            assert_eq!(
                mk(l) == mk(r),
                expect,
                "({l:?} == {r:?}) should be {expect}"
            );
        }

        // `==` needs no `DefaultViewInstance`.
        assert!(MessageFieldView::set(1i32) == MessageFieldView::set(1));
        assert!(MessageFieldView::set(1i32) != MessageFieldView::unset());
    }

    #[test]
    fn message_field_view_hash_agrees_with_equality() {
        fn hash_of<H: core::hash::Hash>(value: &H) -> u64 {
            use core::hash::Hasher;
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            value.hash(&mut hasher);
            hasher.finish()
        }
        let unset: MessageFieldView<i32> = MessageFieldView::unset();
        assert_eq!(hash_of(&unset), hash_of(&None::<&i32>));
        assert_eq!(hash_of(&MessageFieldView::set(7i32)), hash_of(&Some(&7i32)));
        assert_ne!(hash_of(&unset), hash_of(&MessageFieldView::set(0i32)));
    }

    // ── RepeatedView ─────────────────────────────────────────────────────

    #[test]
    fn repeated_view_new_and_accessors() {
        let rv = RepeatedView::new(alloc::vec![10, 20, 30]);
        assert_eq!(rv.len(), 3);
        assert!(!rv.is_empty());
        assert_eq!(&*rv, &[10, 20, 30]);
    }

    #[test]
    fn repeated_view_default_is_empty() {
        let rv: RepeatedView<'_, u8> = RepeatedView::default();
        assert!(rv.is_empty());
        assert_eq!(rv.len(), 0);
    }

    #[test]
    fn repeated_view_push_and_iter() {
        let mut rv = RepeatedView::<i32>::default();
        rv.push(1);
        rv.push(2);
        let collected: alloc::vec::Vec<_> = rv.iter().copied().collect();
        assert_eq!(collected, alloc::vec![1, 2]);
    }

    // ── UnknownFieldsView::push_record (coalescing + limit) ────────────

    /// A test context at full depth with `n` unknown-field slots, leaking
    /// the cell so the context can outlive this helper.
    fn record_ctx(n: usize) -> crate::DecodeContext<'static> {
        let limit = alloc::boxed::Box::leak(alloc::boxed::Box::new(core::cell::Cell::new(n)));
        crate::DecodeContext::new(crate::RECURSION_LIMIT, limit)
    }

    #[test]
    fn push_record_coalesces_adjacent_records() {
        // Buffer holds three consecutive 2-byte records: they coalesce into
        // a single span, but each still consumes one allowance slot.
        let buf: &[u8] = &[0x08, 0x00, 0x08, 0x01, 0x08, 0x02];
        let ctx = record_ctx(3);
        let mut ufv = UnknownFieldsView::new();
        ufv.push_record(&buf[0..], 2, ctx).unwrap();
        ufv.push_record(&buf[2..], 2, ctx).unwrap();
        ufv.push_record(&buf[4..], 2, ctx).unwrap();
        assert_eq!(ufv.encoded_len(), 6);
        assert_eq!(ufv.records_slice().len(), 1, "coalesced into one span");
        let mut out = alloc::vec::Vec::new();
        ufv.write_to(&mut out);
        assert_eq!(out, buf);
        assert_eq!(ctx.remaining_unknown_fields(), 0, "one slot per record");
    }

    #[test]
    fn push_record_non_adjacent_records_use_separate_slots() {
        let buf: &[u8] = &[0x08, 0x00, 0xFF, 0x08, 0x01];
        let ctx = record_ctx(2);
        let mut ufv = UnknownFieldsView::new();
        ufv.push_record(&buf[0..], 2, ctx).unwrap();
        // Skip buf[2] — the next record is not adjacent to the previous one.
        ufv.push_record(&buf[3..], 2, ctx).unwrap();
        assert_eq!(ufv.encoded_len(), 4);
        assert_eq!(ctx.remaining_unknown_fields(), 0, "two slots consumed");
    }

    #[test]
    fn push_record_enforces_limit_per_record() {
        // Before the per-record accounting fix, a coalesced run consumed
        // one slot at decode and one slot per record at conversion, so an
        // over-limit contiguous run decoded as a view and then failed to
        // convert. Now it fails at push time.
        let buf: &[u8] = &[0x08, 0x00, 0x08, 0x01, 0x08, 0x02];
        let ctx = record_ctx(1);
        let mut ufv = UnknownFieldsView::new();
        ufv.push_record(&buf[0..], 2, ctx).unwrap();
        // Non-adjacent record (the one at buf[2..4] was skipped): new span.
        assert_eq!(
            ufv.push_record(&buf[4..], 2, ctx),
            Err(crate::DecodeError::UnknownFieldLimitExceeded)
        );
        // Coalescing saves a span slot, not allowance: at zero remaining
        // even an adjacent record is rejected, keeping the decode-time
        // count equal to the count to_owned re-materializes.
        assert_eq!(
            ufv.push_record(&buf[2..], 2, ctx),
            Err(crate::DecodeError::UnknownFieldLimitExceeded)
        );
    }

    #[test]
    fn push_record_charges_group_records_per_nested_field() {
        // One group record (field 1) holding two nested varint fields:
        // to_owned materializes three UnknownFields (group + 2 nested), so
        // decode must charge three slots.
        let buf: &[u8] = &[0x0b, 0x08, 0x00, 0x08, 0x01, 0x0c];
        let ctx = record_ctx(2);
        let mut ufv = UnknownFieldsView::new();
        assert_eq!(
            ufv.push_record(buf, buf.len(), ctx),
            Err(crate::DecodeError::UnknownFieldLimitExceeded)
        );

        let ctx = record_ctx(3);
        let mut ufv = UnknownFieldsView::new();
        ufv.push_record(buf, buf.len(), ctx).unwrap();
        assert_eq!(ctx.remaining_unknown_fields(), 0, "group + 2 nested");
        let owned = ufv.to_owned().expect("decode allowance covers replay");
        assert_eq!(owned.iter().count(), 1, "one top-level group field");
    }

    #[test]
    fn push_record_charges_nested_groups_recursively() {
        // group 1 { varint; group 2 { varint } } — four materializable
        // fields, so four slots.
        let buf: &[u8] = &[0x0b, 0x08, 0x00, 0x13, 0x08, 0x01, 0x14, 0x0c];
        let ctx = record_ctx(3);
        let mut ufv = UnknownFieldsView::new();
        assert_eq!(
            ufv.push_record(buf, buf.len(), ctx),
            Err(crate::DecodeError::UnknownFieldLimitExceeded)
        );

        let ctx = record_ctx(4);
        let mut ufv = UnknownFieldsView::new();
        ufv.push_record(buf, buf.len(), ctx).unwrap();
        assert_eq!(ctx.remaining_unknown_fields(), 0);
        ufv.to_owned().expect("decode allowance covers replay");
    }

    #[test]
    fn push_raw_disables_coalescing_for_next_record() {
        let buf: &[u8] = &[0x08, 0x00, 0x08, 0x01];
        let ctx = record_ctx(2);
        let mut ufv = UnknownFieldsView::new();
        ufv.push_raw(&buf[0..2]);
        // Adjacent on the wire, but push_raw cleared the tail, so this must
        // open a fresh span (a manual span has no trusted buffer position).
        ufv.push_record(&buf[2..], 2, ctx).unwrap();
        assert_eq!(ctx.remaining_unknown_fields(), 1);
        assert_eq!(ufv.encoded_len(), 4);
    }

    #[test]
    fn push_record_rejects_span_past_tail_end() {
        let buf: &[u8] = &[0x08, 0x00];
        let ctx = record_ctx(1);
        let mut ufv = UnknownFieldsView::new();
        assert_eq!(
            ufv.push_record(buf, 3, ctx),
            Err(crate::DecodeError::UnexpectedEof)
        );
    }

    #[test]
    fn coalesced_span_to_owned_parses_every_record() {
        let buf: &[u8] = &[0x08, 0x00, 0x08, 0x01, 0x08, 0x02];
        let ctx = record_ctx(3);
        let mut ufv = UnknownFieldsView::new();
        for i in 0..3 {
            ufv.push_record(&buf[2 * i..], 2, ctx).unwrap();
        }
        let owned = ufv.to_owned().unwrap();
        assert_eq!(owned.iter().count(), 3, "all records parsed");
    }

    #[test]
    fn decode_time_allowance_always_covers_to_owned() {
        // The invariant push_record's accounting exists for: any run that
        // decodes within the allowance converts within the captured
        // allowance. Here the record count exactly exhausts the limit and
        // the run coalesces into one span.
        let buf: &[u8] = &[0x08, 0x00, 0x08, 0x01, 0x08, 0x02];
        let ctx = record_ctx(3);
        let mut ufv = UnknownFieldsView::new();
        for i in 0..3 {
            ufv.push_record(&buf[2 * i..], 2, ctx).unwrap();
        }
        assert_eq!(ufv.records_slice().len(), 1, "coalesced into one span");
        assert_eq!(ctx.remaining_unknown_fields(), 0, "limit exactly used");
        let owned = ufv.to_owned().expect("decode succeeded, so convert must");
        assert_eq!(owned.iter().count(), 3);
    }

    #[test]
    fn to_owned_of_manual_view_uses_default_allowance() {
        // push_raw spans are never charged at decode time; to_owned grants
        // the default limit for them.
        let mut ufv = UnknownFieldsView::new();
        ufv.push_raw(&[0x08, 0x00]);
        let owned = ufv.to_owned().unwrap();
        assert_eq!(owned.iter().count(), 1);
    }

    #[test]
    fn to_owned_covers_records_pushed_under_different_contexts() {
        // The replay budget is the accumulated charge total, not a snapshot
        // of any single context's remaining allowance — so a view merged
        // across decode passes with unrelated contexts still converts.
        let buf: &[u8] = &[0x08, 0x00, 0x08, 0x01, 0x08, 0x02];
        let mut ufv = UnknownFieldsView::new();
        let tight = record_ctx(1);
        ufv.push_record(&buf[0..], 2, tight).unwrap();
        let fresh = record_ctx(2);
        ufv.push_record(&buf[2..], 2, fresh).unwrap();
        ufv.push_record(&buf[4..], 2, fresh).unwrap();
        let owned = ufv.to_owned().expect("every push succeeded");
        assert_eq!(owned.iter().count(), 3);
    }

    #[test]
    fn to_owned_replays_deep_groups_decoded_under_raised_recursion_limit() {
        // Replay depth comes from the nesting tracked at decode time, not
        // the fixed RECURSION_LIMIT — a group nested deeper than the
        // default (decodable only under a raised recursion limit) must
        // still convert.
        let deep = crate::RECURSION_LIMIT as usize + 20;
        let mut buf = alloc::vec![0x0bu8; deep]; // StartGroup ×deep
        buf.resize(2 * deep, 0x0c); // EndGroup ×deep
        let ctx = record_ctx(deep);
        let mut ufv = UnknownFieldsView::new();
        ufv.push_record(&buf, buf.len(), ctx).unwrap();
        assert_eq!(ctx.remaining_unknown_fields(), 0, "one slot per group");
        ufv.to_owned().expect("decode succeeded, so convert must");
    }

    #[test]
    fn to_owned_of_malformed_manual_span_fails() {
        // The replay error path stays live for manually built views: a
        // push_raw span that is not a complete record fails to parse.
        let mut ufv = UnknownFieldsView::new();
        ufv.push_raw(&[0xFF]);
        assert!(ufv.to_owned().is_err());
    }

    #[test]
    fn to_owned_of_manual_flood_over_default_limit_fails() {
        // The replay limit stays live for manually built views: push_raw
        // spans get the default allowance, no more — the memory-
        // amplification bound survives even though wire-decoded views
        // cannot hit it (decode charges the allowance up front).
        let n = crate::DEFAULT_UNKNOWN_FIELD_LIMIT + 1;
        let mut buf = alloc::vec::Vec::with_capacity(2 * n);
        for _ in 0..n {
            buf.extend_from_slice(&[0x08, 0x00]);
        }
        let mut ufv = UnknownFieldsView::new();
        ufv.push_raw(&buf);
        assert_eq!(
            ufv.to_owned(),
            Err(crate::DecodeError::UnknownFieldLimitExceeded)
        );
    }

    #[test]
    fn repeated_view_reserve_grows_capacity() {
        let mut rv = RepeatedView::<u32>::default();
        rv.reserve(64);
        assert!(rv.elements.capacity() >= 64);
        // Reserve must not produce visible elements.
        assert!(rv.is_empty());
        // reserve(0) is a no-op and must not panic.
        rv.reserve(0);
        // Reserve after pushes adds capacity above current len.
        rv.push(1);
        rv.push(2);
        rv.reserve(100);
        assert_eq!(rv.len(), 2);
        assert!(rv.elements.capacity() >= 102);
        // Subsequent reserve calls must not corrupt the existing elements.
        let collected: alloc::vec::Vec<_> = rv.iter().copied().collect();
        assert_eq!(collected, alloc::vec![1, 2]);
    }

    #[test]
    fn repeated_view_with_borrowed_str() {
        let data = alloc::string::String::from("hello world");
        let parts: alloc::vec::Vec<&str> = data.split_whitespace().collect();
        let rv = RepeatedView::new(parts);
        assert_eq!(rv.len(), 2);
        assert_eq!(rv[0], "hello");
        assert_eq!(rv[1], "world");
    }

    #[test]
    fn repeated_view_into_iter_by_ref() {
        let rv = RepeatedView::new(alloc::vec![1, 2, 3]);
        let sum: i32 = (&rv).into_iter().sum();
        assert_eq!(sum, 6);
        // `for x in &rv` syntax works:
        let mut count = 0;
        for _ in &rv {
            count += 1;
        }
        assert_eq!(count, 3);
    }

    #[test]
    fn repeated_view_into_iter_by_value() {
        let rv = RepeatedView::new(alloc::vec![
            alloc::string::String::from("a"),
            alloc::string::String::from("b"),
        ]);
        let collected: alloc::vec::Vec<_> = rv.into_iter().collect();
        assert_eq!(collected, alloc::vec!["a".to_string(), "b".to_string()]);
    }

    // ── MapView ──────────────────────────────────────────────────────────

    #[test]
    fn map_view_get_with_borrow() {
        let mut mv = MapView::<&str, i32>::default();
        mv.push("apples", 3);
        mv.push("bananas", 5);

        // Ergonomic: get("key") works via Borrow<str> on &str
        assert_eq!(mv.get("apples"), Some(&3));
        assert_eq!(mv.get("bananas"), Some(&5));
        assert_eq!(mv.get("oranges"), None);

        // Old style still works
        assert_eq!(mv.get(&"apples"), Some(&3));
    }

    #[test]
    fn map_view_contains_key_with_borrow() {
        let mut mv = MapView::<&str, i32>::default();
        mv.push("key", 1);

        assert!(mv.contains_key("key"));
        assert!(!mv.contains_key("missing"));
    }

    #[test]
    fn map_view_get_last_write_wins() {
        let mut mv = MapView::<&str, i32>::default();
        mv.push("x", 1);
        mv.push("x", 2);
        assert_eq!(mv.get("x"), Some(&2));
    }

    #[test]
    fn map_view_iter_unique_dedups_last_write_wins() {
        let mut mv = MapView::<&str, i32>::default();
        mv.push("a", 1);
        mv.push("b", 2);
        mv.push("a", 3); // duplicate key — only this entry survives for "a"
        mv.push("c", 4);
        mv.push("b", 5); // duplicate key — only this entry survives for "b"

        assert_eq!(mv.len(), 5, "iter() preserves all wire entries");
        assert_eq!(mv.len_unique(), 3, "len_unique() counts distinct keys");

        let unique: alloc::vec::Vec<_> = mv.iter_unique().collect();
        assert_eq!(unique, [&("a", 3), &("c", 4), &("b", 5)]);
    }

    #[test]
    fn map_view_iter_unique_all_duplicates() {
        let mut mv = MapView::<&str, i32>::default();
        mv.push("a", 1);
        mv.push("a", 2);
        mv.push("a", 3);
        assert_eq!(mv.len_unique(), 1);
        assert_eq!(
            mv.iter_unique().collect::<alloc::vec::Vec<_>>(),
            [&("a", 3)]
        );
    }

    #[test]
    fn map_view_iter_unique_no_duplicates() {
        let mut mv = MapView::<i32, &str>::default();
        mv.push(1, "x");
        mv.push(2, "y");
        assert_eq!(mv.len_unique(), 2);
        assert_eq!(
            mv.iter_unique().collect::<alloc::vec::Vec<_>>(),
            [&(1, "x"), &(2, "y")]
        );
    }

    #[test]
    fn map_view_iter_unique_empty() {
        let mv = MapView::<&str, i32>::default();
        assert_eq!(mv.len_unique(), 0);
        assert_eq!(mv.iter_unique().count(), 0);
    }

    #[test]
    fn map_view_len_unique_matches_iter_unique_at_small_and_large_sizes() {
        // Cover the allocation-free path, both sides of the cutoff, and
        // larger maps with interleaved duplicate and distinct keys.
        for size in [0usize, 1, 2, 3, 5, 6, 7, 8, 9, 32, 257, 4096] {
            for distinct in [1usize, 2, 3, 5, 7, 17, 64] {
                let entries: alloc::vec::Vec<_> = (0..size)
                    .map(|i| (((i * 11) % distinct) as i32, i))
                    .collect();
                let mv = MapView::new(entries);
                assert_eq!(
                    mv.len_unique(),
                    mv.iter_unique().len(),
                    "size {size}, distinct {distinct}"
                );
            }
        }
    }

    /// A key that counts how many times it is compared, so the dedup's
    /// complexity can be asserted without timing anything.
    ///
    /// Both `eq` and `cmp` are counted. Counting only `cmp` would miss an
    /// equality-based pairwise scan entirely — which is exactly the shape
    /// this guard exists to catch.
    #[derive(Debug, Clone, Copy, Eq)]
    struct CountingKey(u32);

    // Process-global and tests run in parallel: only one test may use
    // `CountingKey`, or the counts interleave.
    static CMPS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

    fn bump() {
        CMPS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }

    impl PartialEq for CountingKey {
        fn eq(&self, other: &Self) -> bool {
            bump();
            self.0 == other.0
        }
    }
    impl PartialOrd for CountingKey {
        fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
            Some(self.cmp(other))
        }
    }
    impl Ord for CountingKey {
        fn cmp(&self, other: &Self) -> core::cmp::Ordering {
            bump();
            self.0.cmp(&other.0)
        }
    }

    #[test]
    fn map_view_iter_unique_is_not_quadratic_on_distinct_keys() {
        use core::sync::atomic::Ordering;

        // All-distinct keys are what ordinary well-formed wire data looks
        // like, and they are the shape a pairwise scan handles worst: its
        // early exit only fires on a duplicate, so having none means every
        // scan runs to the end. That is what this guard watches for.
        const N: u32 = 4096;
        let entries: alloc::vec::Vec<_> = (0..N).map(|i| (CountingKey(i), i)).collect();
        let mv = MapView::new(entries);

        CMPS.store(0, Ordering::Relaxed);
        let seen = mv.iter_unique().count();
        let cmps = CMPS.load(Ordering::Relaxed);

        assert_eq!(seen, N as usize, "every distinct key survives");
        // n log2 n is ~49k here; the pairwise scan would be ~8.4M. Two orders
        // of magnitude apart, so this bound is loose enough not to be brittle
        // and tight enough that a return to quadratic cannot slip past.
        let budget = 100 * N as usize;
        assert!(
            cmps < budget,
            "dedup of {N} distinct keys took {cmps} comparisons, over the {budget} budget — \
             this is the quadratic regression guard"
        );
    }

    #[test]
    fn map_view_iter_unique_keeps_last_occurrence_across_many_duplicates() {
        // Interleaved duplicates, with the final round written in a scrambled
        // key order so that wire order of the survivors differs from key
        // order — the assertion can then tell the two apart.
        let mut mv = MapView::<i32, i32>::default();
        for round in 0..3 {
            for key in 0..8 {
                mv.push(key, round * 100 + key);
            }
        }
        let last_round = [5, 2, 7, 0, 3, 6, 1, 4];
        for key in last_round {
            mv.push(key, 300 + key);
        }
        let unique: alloc::vec::Vec<_> = mv.iter_unique().copied().collect();
        let expected: alloc::vec::Vec<(i32, i32)> =
            last_round.iter().map(|&k| (k, 300 + k)).collect();
        assert_eq!(unique, expected, "last write wins, survivors in wire order");
        assert_eq!(mv.len_unique(), 8);
        assert_eq!(mv.iter_unique().len(), 8, "exact size hint");
        assert_eq!(mv.len(), 32, "iter() still sees every wire entry");
    }

    #[test]
    fn map_view_iter_unique_small_maps() {
        // n = 1 takes the no-sort early return; n = 2 with a duplicate is the
        // smallest input that reaches the sort and the run compaction.
        let one = MapView::new(alloc::vec![("k", 1)]);
        assert_eq!(
            one.iter_unique().copied().collect::<alloc::vec::Vec<_>>(),
            [("k", 1)]
        );
        assert_eq!(one.len_unique(), 1);

        let two_dup = MapView::new(alloc::vec![("k", 1), ("k", 2)]);
        assert_eq!(
            two_dup
                .iter_unique()
                .copied()
                .collect::<alloc::vec::Vec<_>>(),
            [("k", 2)]
        );
        assert_eq!(two_dup.len_unique(), 1);

        let two_distinct = MapView::new(alloc::vec![("b", 1), ("a", 2)]);
        assert_eq!(
            two_distinct
                .iter_unique()
                .copied()
                .collect::<alloc::vec::Vec<_>>(),
            [("b", 1), ("a", 2)],
            "wire order, not key order"
        );
    }

    #[test]
    fn map_view_keys_and_values() {
        let mut mv = MapView::<&str, i32>::default();
        mv.push("a", 1);
        mv.push("b", 2);
        mv.push("c", 3);

        let keys: alloc::vec::Vec<_> = mv.keys().copied().collect();
        assert_eq!(keys, alloc::vec!["a", "b", "c"]);

        let values: alloc::vec::Vec<_> = mv.values().copied().collect();
        assert_eq!(values, alloc::vec![1, 2, 3]);
    }

    #[test]
    fn map_view_keys_and_values_empty() {
        let mv = MapView::<&str, i32>::default();
        assert_eq!(mv.keys().count(), 0);
        assert_eq!(mv.values().count(), 0);
    }

    #[test]
    fn map_view_into_iter_collect_to_hashmap() {
        let mut mv = MapView::<&str, i32>::default();
        mv.push("a", 1);
        mv.push("b", 2);
        mv.push("a", 3); // duplicate — last-write-wins on collect
        let m: crate::__private::HashMap<&str, i32> = mv.into_iter().collect();
        assert_eq!(m.len(), 2);
        assert_eq!(m.get("a"), Some(&3)); // last value kept
        assert_eq!(m.get("b"), Some(&2));
    }

    // ── bytes_from_source ────────────────────────────────────────────────

    #[test]
    fn bytes_from_source_none_copies() {
        let data: &[u8] = b"hello";
        let out = bytes_from_source(None, data);
        assert_eq!(&out[..], data);
        assert_ne!(out.as_ptr(), data.as_ptr()); // distinct allocation
    }

    #[test]
    fn bytes_from_source_some_within_is_slice_ref() {
        let parent = Bytes::copy_from_slice(b"hello world");
        let slice = &parent[6..11];
        let out = bytes_from_source(Some(&parent), slice);
        assert_eq!(&out[..], b"world");
        // slice_ref shares the same backing storage — same pointer.
        assert_eq!(out.as_ptr(), slice.as_ptr());
    }

    #[test]
    fn bytes_from_source_some_outside_falls_back_to_copy() {
        let parent = Bytes::copy_from_slice(b"hello");
        let outside: &[u8] = b"world"; // static, not in `parent`
        let out = bytes_from_source(Some(&parent), outside);
        assert_eq!(&out[..], b"world");
        assert_ne!(out.as_ptr(), outside.as_ptr());
    }

    #[test]
    fn bytes_from_source_empty_returns_new() {
        let parent = Bytes::copy_from_slice(b"hello");
        assert!(bytes_from_source(Some(&parent), &[]).is_empty());
        assert!(bytes_from_source(None, &[]).is_empty());
    }

    #[test]
    fn bytes_from_source_full_range() {
        let parent = Bytes::copy_from_slice(b"hello");
        let out = bytes_from_source(Some(&parent), &parent[..]);
        assert_eq!(out.as_ptr(), parent.as_ptr());
        assert_eq!(out.len(), parent.len());
    }

    // ── UnknownFieldsView ────────────────────────────────────────────────

    #[test]
    fn unknown_fields_view_new_is_empty() {
        let uf = UnknownFieldsView::new();
        assert!(uf.is_empty());
        assert_eq!(uf.encoded_len(), 0);
    }

    #[test]
    fn unknown_fields_view_push_raw_and_encoded_len() {
        let mut uf = UnknownFieldsView::new();
        uf.push_raw(&[0x08, 0x01]); // field 1, varint 1
        uf.push_raw(&[0x10, 0x02]); // field 2, varint 2
        assert!(!uf.is_empty());
        assert_eq!(uf.encoded_len(), 4);
    }

    #[test]
    fn unknown_fields_view_to_owned_single_field() {
        // Build a valid unknown field: tag for field 99, varint wire type,
        // value 42.  Tag = (99 << 3) | 0 = 792 = varint bytes [0x98, 0x06].
        let span: &[u8] = &[0x98, 0x06, 0x2A];
        let mut uf = UnknownFieldsView::new();
        uf.push_raw(span);

        let owned = uf.to_owned().expect("valid wire data");
        assert_eq!(owned.len(), 1);
        let field = owned.iter().next().unwrap();
        assert_eq!(field.number, 99);
        assert_eq!(
            field.data,
            crate::unknown_fields::UnknownFieldData::Varint(42)
        );
    }

    #[test]
    fn unknown_fields_view_to_owned_multiple_fields() {
        let mut uf = UnknownFieldsView::new();
        // Field 1, varint, value 7:  tag = (1<<3)|0 = 0x08, value = 0x07
        uf.push_raw(&[0x08, 0x07]);
        // Field 2, fixed32, value 0x01020304:
        //   tag = (2<<3)|5 = 0x15, then 4 LE bytes
        uf.push_raw(&[0x15, 0x04, 0x03, 0x02, 0x01]);

        let owned = uf.to_owned().expect("valid wire data");
        assert_eq!(owned.len(), 2);

        let mut it = owned.iter();
        let f1 = it.next().unwrap();
        assert_eq!(f1.number, 1);
        assert_eq!(f1.data, crate::unknown_fields::UnknownFieldData::Varint(7));

        let f2 = it.next().unwrap();
        assert_eq!(f2.number, 2);
        assert_eq!(
            f2.data,
            crate::unknown_fields::UnknownFieldData::Fixed32(0x01020304)
        );
    }

    #[test]
    fn unknown_fields_view_to_owned_malformed_returns_error() {
        // A truncated tag (high continuation bit, then EOF).
        let mut uf = UnknownFieldsView::new();
        uf.push_raw(&[0x80]);
        assert!(uf.to_owned().is_err());
    }

    #[test]
    fn unknown_fields_view_to_owned_includes_synthetic_varint_records() {
        let ctx = record_ctx(1);
        let mut uf = UnknownFieldsView::new();
        uf.push_varint(3, 99, ctx).unwrap();
        assert_eq!(ctx.remaining_unknown_fields(), 0);

        let owned = uf.to_owned().expect("owned unknown field");
        let fields: Vec<_> = owned.iter().collect();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].number, 3);
        assert!(matches!(
            fields[0].data,
            crate::UnknownFieldData::Varint(99)
        ));
    }

    // ── OwnedView ──────────────────────────────────────────────────────

    // Minimal types to test OwnedView without depending on generated code.

    use crate::message::Message;

    /// A trivial "message" for the owned side of the view contract.
    #[derive(Clone, Debug, Default, PartialEq)]
    struct SimpleMessage {
        pub id: i32,
        pub name: alloc::string::String,
    }

    impl crate::DefaultInstance for SimpleMessage {
        fn default_instance() -> &'static Self {
            static INST: crate::__private::OnceBox<SimpleMessage> =
                crate::__private::OnceBox::new();
            INST.get_or_init(|| alloc::boxed::Box::new(SimpleMessage::default()))
        }
    }

    impl crate::Message for SimpleMessage {
        fn compute_size(&self, _cache: &mut crate::SizeCache) -> u32 {
            let mut size = 0u32;
            if self.id != 0 {
                size += 1 + crate::types::int32_encoded_len(self.id) as u32;
            }
            if !self.name.is_empty() {
                size += 1 + crate::types::string_encoded_len(&self.name) as u32;
            }
            size
        }

        fn write_to(&self, _cache: &mut crate::SizeCache, buf: &mut impl crate::EncodeSink) {
            if self.id != 0 {
                crate::encoding::Tag::new(1, crate::encoding::WireType::Varint).encode(buf);
                crate::types::encode_int32(self.id, buf);
            }
            if !self.name.is_empty() {
                crate::encoding::Tag::new(2, crate::encoding::WireType::LengthDelimited)
                    .encode(buf);
                crate::types::encode_string(&self.name, buf);
            }
        }

        fn merge_field(
            &mut self,
            tag: crate::encoding::Tag,
            buf: &mut impl bytes::Buf,
            _ctx: crate::DecodeContext<'_>,
        ) -> Result<(), DecodeError> {
            match tag.field_number() {
                1 => self.id = crate::types::decode_int32(buf)?,
                2 => crate::types::merge_string(&mut self.name, buf)?,
                _ => crate::encoding::skip_field(tag, buf)?,
            }
            Ok(())
        }

        fn clear(&mut self) {
            self.id = 0;
            self.name.clear();
        }
    }

    /// A zero-copy view of `SimpleMessage`. Borrows `name` as `&str`.
    #[derive(Clone, Debug, Default, PartialEq)]
    struct SimpleMessageView<'a> {
        pub id: i32,
        pub name: &'a str,
    }

    // Via the exported macro, which doubles as its unit test.
    crate::impl_view_reborrow!(SimpleMessageView);

    // Via the exported macro, which doubles as its unit test.
    // SAFETY: `SimpleMessageView<'a>` is generic over `'a`; every impl on it
    // other than the canonical `impl_view_reborrow!` is parametric in `'a`,
    // so none can retain a buffer borrow past `Self`.
    crate::unsafe_impl_view_lifetime_parametric!(SimpleMessageView);

    #[cfg(feature = "json")]
    impl ::serde::Serialize for SimpleMessageView<'_> {
        fn serialize<S: ::serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            use ::serde::ser::SerializeStruct as _;
            let mut st = s.serialize_struct("SimpleMessage", 2)?;
            st.serialize_field("id", &self.id)?;
            st.serialize_field("name", self.name)?;
            st.end()
        }
    }

    impl<'a> MessageView<'a> for SimpleMessageView<'a> {
        type Owned = SimpleMessage;
        fn merge_view_field(
            &mut self,
            _tag: crate::encoding::Tag,
            cur: &'a [u8],
            _before_tag: &'a [u8],
            _ctx: crate::DecodeContext<'_>,
        ) -> Result<&'a [u8], DecodeError> {
            Ok(cur)
        }

        fn decode_view(buf: &'a [u8]) -> Result<Self, DecodeError> {
            let mut view = SimpleMessageView::default();
            let mut cursor: &'a [u8] = buf;
            while !cursor.is_empty() {
                let tag = crate::encoding::Tag::decode(&mut cursor)?;
                match tag.field_number() {
                    1 => view.id = crate::types::decode_int32(&mut cursor)?,
                    2 => view.name = crate::types::borrow_str(&mut cursor)?,
                    _ => crate::encoding::skip_field(tag, &mut cursor)?,
                }
            }
            Ok(view)
        }

        fn to_owned_message(&self) -> Result<SimpleMessage, DecodeError> {
            Ok(SimpleMessage {
                id: self.id,
                name: self.name.into(),
            })
        }
    }

    impl<'a> ViewEncode<'a> for SimpleMessageView<'a> {
        fn compute_size(&self, _cache: &mut crate::SizeCache) -> u32 {
            let mut size = 0u32;
            if self.id != 0 {
                size += 1 + crate::types::int32_encoded_len(self.id) as u32;
            }
            if !self.name.is_empty() {
                size += 1 + crate::types::string_encoded_len(self.name) as u32;
            }
            size
        }

        fn write_to(&self, _cache: &mut crate::SizeCache, buf: &mut impl crate::EncodeSink) {
            if self.id != 0 {
                crate::encoding::Tag::new(1, crate::encoding::WireType::Varint).encode(buf);
                crate::types::encode_int32(self.id, buf);
            }
            if !self.name.is_empty() {
                crate::encoding::Tag::new(2, crate::encoding::WireType::LengthDelimited)
                    .encode(buf);
                crate::types::encode_string(self.name, buf);
            }
        }
    }

    /// Encode a SimpleMessage to Bytes for testing.
    fn encode_simple(id: i32, name: &str) -> Bytes {
        let msg = SimpleMessage {
            id,
            name: name.into(),
        };
        Bytes::from(msg.encode_to_vec())
    }

    // The `contiguous_sink_` prefix is the filter for the `Miri` CI step that
    // covers the pre-sized cursor.
    #[test]
    fn contiguous_sink_view_encode_matches_owned() {
        let view = SimpleMessageView {
            id: 300,
            name: "view",
        };
        let owned = SimpleMessage {
            id: 300,
            name: "view".into(),
        };
        let expected = owned.encode_to_vec();
        assert_eq!(view.encode_to_vec(), expected);

        let mut bytes_mut = bytes::BytesMut::new();
        view.encode(&mut bytes_mut);
        assert_eq!(&bytes_mut[..], &expected[..]);

        let mut roomy = alloc::vec::Vec::with_capacity(64);
        view.encode_length_delimited(&mut roomy);
        assert_eq!(roomy[0] as usize, expected.len());
        assert_eq!(&roomy[1..], &expected[..]);

        let mut rope = crate::Rope::new();
        view.encode(&mut rope);
        assert_eq!(&rope.to_contiguous_bytes()[..], &expected[..]);

        let mut bounded = alloc::vec::Vec::new();
        let len = view.try_encode_bounded(64, &mut bounded);
        assert_eq!(len, Ok(expected.len() as u32));
        assert_eq!(bounded, expected);
    }

    /// A `BufMut` with room receives the view through `advance_mut`, not
    /// through `put_*`.
    #[test]
    fn contiguous_sink_view_encode_writes_in_place() {
        let view = SimpleMessageView {
            id: 300,
            name: "view",
        };
        let mut probe = crate::test_doubles::Probe::default();
        probe.inner.reserve(64);
        view.encode(&mut probe);
        assert_eq!((probe.advance_mut_calls, probe.put_slice_calls), (1, 0));
        assert_eq!(probe.inner.len(), view.encoded_len() as usize);
    }

    #[test]
    fn owned_view_decode_and_reborrow() {
        let bytes = encode_simple(42, "hello");
        let view = OwnedView::<SimpleMessageView<'static>>::decode(bytes).unwrap();

        // Field access via reborrow — the borrow is tied to `view`.
        assert_eq!(view.reborrow().id, 42);
        assert_eq!(view.reborrow().name, "hello");
    }

    #[test]
    fn owned_view_to_owned_message() {
        let bytes = encode_simple(7, "world");
        let view = OwnedView::<SimpleMessageView<'static>>::decode(bytes).unwrap();
        let owned = view.to_owned_message();

        assert_eq!(owned.id, 7);
        assert_eq!(owned.name, "world");
    }

    /// A view whose `to_owned_message` breaks the wire-decode ⇒ convert
    /// contract, standing in for a buggy hand-written impl.
    #[derive(Clone, Debug, Default, PartialEq)]
    struct ContractBreakingView<'a>(core::marker::PhantomData<&'a ()>);

    crate::impl_view_reborrow!(ContractBreakingView);

    // SAFETY: holds no borrows at all (`PhantomData` only); every impl is
    // parametric in `'a`.
    unsafe impl ViewLifetimeParametric for ContractBreakingView<'static> {}

    impl<'a> MessageView<'a> for ContractBreakingView<'a> {
        type Owned = SimpleMessage;
        fn merge_view_field(
            &mut self,
            _tag: crate::encoding::Tag,
            cur: &'a [u8],
            _before_tag: &'a [u8],
            _ctx: crate::DecodeContext<'_>,
        ) -> Result<&'a [u8], DecodeError> {
            Ok(cur)
        }
        fn decode_view(_buf: &'a [u8]) -> Result<Self, DecodeError> {
            Ok(Self(core::marker::PhantomData))
        }
        fn to_owned_message(&self) -> Result<SimpleMessage, DecodeError> {
            Err(DecodeError::UnknownFieldLimitExceeded)
        }
    }

    #[test]
    #[should_panic(expected = "wire-decode => convert contract")]
    fn owned_view_panics_when_impl_breaks_convert_contract() {
        // The infallible signature rests on the decode ⇒ convert invariant;
        // an impl that violates it must fail loudly, not silently.
        let view = OwnedView::<ContractBreakingView<'static>>::decode(Bytes::new()).unwrap();
        let _ = view.to_owned_message();
    }

    /// Every `OwnedView` path that touches `V` — decode, `Debug`, `Clone`,
    /// `PartialEq`, `reborrow`, `to_owned_message`, drop — on a hand-written
    /// parametric view, so Miri can confirm none of them reads the buffer
    /// after its handle drops (CI runs this under Miri; see
    /// `.github/workflows/ci.yml`). The negative case — a non-parametric
    /// view reaching the forged `'static` buffer — is the `compile_fail`
    /// doctest on [`ViewLifetimeParametric`].
    ///
    /// Handles go out of scope instead of being passed to `drop`: Miri
    /// protects the forged `&'static [u8]` inside a by-value `OwnedView`
    /// argument for the callee's whole frame, so freeing the `Bytes` in that
    /// frame is reported as UB even though nothing reads through it.
    #[test]
    fn owned_view_lifetime_parametric_contract() {
        let bytes = encode_simple(9, "parametric");
        let (cloned, owned) = {
            let view = OwnedView::<SimpleMessageView<'static>>::decode(bytes).unwrap();
            let cloned = view.clone();
            assert_eq!(view, cloned);
            assert_eq!(alloc::format!("{view:?}"), alloc::format!("{cloned:?}"));
            assert_eq!(view.reborrow().name, "parametric");
            (cloned, view.to_owned_message())
            // `view` drops here, before the clone is read.
        };
        // The clone holds its own `Bytes` handle, so its buffer is still alive.
        assert_eq!(cloned.reborrow().name, "parametric");
        {
            let _last = cloned;
            // The last handle drops here; `owned` copied the string out.
        }
        assert_eq!(owned.id, 9);
        assert_eq!(owned.name, "parametric");
    }

    /// `OwnedView`'s `Serialize` goes through `reborrow`, so the view's own
    /// impl is invoked on `SimpleMessageView<'b>`, never on the
    /// `'static`-typed value.
    #[cfg(feature = "json")]
    #[test]
    fn owned_view_serialize_delegates_through_reborrow() {
        let view = OwnedView::<SimpleMessageView<'static>>::decode(encode_simple(3, "js")).unwrap();
        let json = ::serde_json::to_string(&view).unwrap();
        assert_eq!(json, ::serde_json::to_string(view.reborrow()).unwrap());
        assert_eq!(json, r#"{"id":3,"name":"js"}"#);
    }

    #[test]
    fn owned_view_debug_delegates_to_view() {
        let bytes = encode_simple(1, "test");
        let view = OwnedView::<SimpleMessageView<'static>>::decode(bytes).unwrap();
        let debug = alloc::format!("{:?}", view);
        assert!(debug.contains("test"));
        assert!(debug.contains("1"));
    }

    #[test]
    fn owned_view_bytes_accessor() {
        let bytes = encode_simple(5, "data");
        let original_len = bytes.len();
        let view = OwnedView::<SimpleMessageView<'static>>::decode(bytes).unwrap();

        assert_eq!(view.bytes().len(), original_len);
    }

    #[test]
    fn owned_view_into_bytes_recovers_buffer() {
        let bytes = encode_simple(99, "recover");
        let expected = bytes.clone();
        let view = OwnedView::<SimpleMessageView<'static>>::decode(bytes).unwrap();
        let recovered = view.into_bytes();

        assert_eq!(recovered, expected);
    }

    #[test]
    fn owned_view_decode_invalid_data_returns_error() {
        // Truncated varint
        let bad = Bytes::from_static(&[0x08, 0x80]);
        let result = OwnedView::<SimpleMessageView<'static>>::decode(bad);
        assert!(result.is_err());
    }

    #[test]
    fn owned_view_empty_message() {
        let bytes = Bytes::from_static(&[]);
        let view = OwnedView::<SimpleMessageView<'static>>::decode(bytes).unwrap();
        assert_eq!(view.reborrow().id, 0);
        assert_eq!(view.reborrow().name, "");
    }

    #[test]
    fn owned_view_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<OwnedView<SimpleMessageView<'static>>>();
    }

    #[test]
    fn owned_view_from_owned_roundtrips() {
        let msg = SimpleMessage {
            id: 99,
            name: "roundtrip".into(),
        };
        let view = OwnedView::<SimpleMessageView<'static>>::from_owned(&msg).expect("from_owned");
        assert_eq!(view.reborrow().id, 99);
        assert_eq!(view.reborrow().name, "roundtrip");

        let back = view.to_owned_message();
        assert_eq!(back, msg);
    }

    #[test]
    fn owned_view_decode_with_options() {
        let bytes = encode_simple(42, "opts");
        let opts = crate::DecodeOptions::new().with_max_message_size(1024);
        let view =
            OwnedView::<SimpleMessageView<'static>>::decode_with_options(bytes, &opts).unwrap();
        assert_eq!(view.reborrow().id, 42);
        assert_eq!(view.reborrow().name, "opts");
    }

    #[test]
    fn owned_view_decode_with_options_rejects_oversized() {
        let bytes = encode_simple(42, "too large");
        let opts = crate::DecodeOptions::new().with_max_message_size(2);
        let result = OwnedView::<SimpleMessageView<'static>>::decode_with_options(bytes, &opts);
        assert!(result.is_err());
    }

    #[test]
    fn owned_view_clone_survives_original_drop() {
        let bytes = encode_simple(42, "cloned");
        let view = OwnedView::<SimpleMessageView<'static>>::decode(bytes).unwrap();
        let cloned = view.clone();
        drop(view); // drop original — clone must still be valid
        assert_eq!(cloned.reborrow().id, 42);
        assert_eq!(cloned.reborrow().name, "cloned");
    }

    #[test]
    fn owned_view_clone_equality() {
        let bytes = encode_simple(42, "eq");
        let view = OwnedView::<SimpleMessageView<'static>>::decode(bytes).unwrap();
        let cloned = view.clone();
        assert_eq!(view, cloned);
    }

    #[test]
    fn owned_view_eq_same_data() {
        let a = OwnedView::<SimpleMessageView<'static>>::decode(encode_simple(1, "x")).unwrap();
        let b = OwnedView::<SimpleMessageView<'static>>::decode(encode_simple(1, "x")).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn owned_view_ne_different_data() {
        let a = OwnedView::<SimpleMessageView<'static>>::decode(encode_simple(1, "x")).unwrap();
        let b = OwnedView::<SimpleMessageView<'static>>::decode(encode_simple(2, "y")).unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn owned_view_into_bytes_after_clone() {
        let bytes = encode_simple(42, "test");
        let expected = bytes.clone();
        let view = OwnedView::<SimpleMessageView<'static>>::decode(bytes).unwrap();
        let cloned = view.clone();
        drop(view); // drop original first
        let recovered = cloned.into_bytes();
        assert_eq!(recovered, expected);
    }

    // The `owned_view_drop*` and `owned_view_into_bytes*` names below are
    // the filter for the `Miri (OwnedView soundness)` CI step; a renamed or
    // differently named test silently leaves that gate.
    #[test]
    fn owned_view_drop_count() {
        use core::sync::atomic::{AtomicUsize, Ordering};

        static DROP_COUNT: AtomicUsize = AtomicUsize::new(0);

        /// A wrapper view that counts drops.
        #[derive(Debug)]
        struct DropCountingView<'a> {
            inner: SimpleMessageView<'a>,
        }

        impl Drop for DropCountingView<'_> {
            fn drop(&mut self) {
                DROP_COUNT.fetch_add(1, Ordering::SeqCst);
            }
        }

        crate::impl_view_reborrow!(DropCountingView);

        // SAFETY: wraps `SimpleMessageView<'a>` (itself `ViewLifetimeParametric`);
        // the `Drop` impl only touches a counter, and every impl other than
        // the canonical `impl_view_reborrow!` is parametric in `'a`.
        unsafe impl ViewLifetimeParametric for DropCountingView<'static> {}

        impl<'a> MessageView<'a> for DropCountingView<'a> {
            type Owned = SimpleMessage;
            fn merge_view_field(
                &mut self,
                _tag: crate::encoding::Tag,
                cur: &'a [u8],
                _before_tag: &'a [u8],
                _ctx: crate::DecodeContext<'_>,
            ) -> Result<&'a [u8], DecodeError> {
                Ok(cur)
            }

            fn decode_view(buf: &'a [u8]) -> Result<Self, DecodeError> {
                Ok(DropCountingView {
                    inner: SimpleMessageView::decode_view(buf)?,
                })
            }

            fn to_owned_message(&self) -> Result<SimpleMessage, DecodeError> {
                self.inner.to_owned_message()
            }
        }

        // Test normal drop: view drops exactly once.
        DROP_COUNT.store(0, Ordering::SeqCst);
        {
            let bytes = encode_simple(1, "drop");
            let _view = OwnedView::<DropCountingView<'static>>::decode(bytes).unwrap();
        }
        assert_eq!(DROP_COUNT.load(Ordering::SeqCst), 1, "normal drop");

        // Test into_bytes: view drops exactly once.
        DROP_COUNT.store(0, Ordering::SeqCst);
        {
            let bytes = encode_simple(2, "into");
            let view = OwnedView::<DropCountingView<'static>>::decode(bytes).unwrap();
            let _bytes = view.into_bytes();
        }
        assert_eq!(DROP_COUNT.load(Ordering::SeqCst), 1, "into_bytes drop");
    }

    /// Dropping an `OwnedView` that arrived as a by-value argument frees the
    /// buffer inside a call that still holds the view's forged `'static`
    /// borrows. Under Miri's field retagging that is UB unless the view is
    /// behind `MaybeDangling`, so this is a Miri regression test (it cannot
    /// fail under plain `cargo test`).
    #[test]
    fn owned_view_drop_by_value_argument() {
        fn consume<V>(v: OwnedView<V>) {
            drop(v);
        }
        let view =
            OwnedView::<SimpleMessageView<'static>>::decode(encode_simple(4, "arg")).unwrap();
        consume(view);
    }

    /// A `V::drop` that panics during `into_bytes` must not drop the view a
    /// second time on the way out.
    #[cfg(feature = "std")]
    #[test]
    fn owned_view_into_bytes_unwinding_view_drop_runs_once() {
        use core::sync::atomic::{AtomicUsize, Ordering};

        static DROP_COUNT: AtomicUsize = AtomicUsize::new(0);

        /// Panics on its first drop only: a re-entrant second drop must not
        /// panic again, or the unwind would abort the process instead of
        /// reaching the assertion below.
        #[derive(Debug)]
        struct PanicOnFirstDropView<'a> {
            inner: SimpleMessageView<'a>,
            /// A heap allocation, so that a regression to dropping the view
            /// twice is a real double free (which Miri flags), not just a
            /// count of two.
            _owned: alloc::string::String,
        }

        impl Drop for PanicOnFirstDropView<'_> {
            fn drop(&mut self) {
                if DROP_COUNT.fetch_add(1, Ordering::SeqCst) == 0 {
                    panic!("first drop");
                }
            }
        }

        crate::impl_view_reborrow!(PanicOnFirstDropView);

        // SAFETY: wraps `SimpleMessageView<'a>` plus an owned `String`; the
        // `Drop` impl touches only a counter, and every impl other than the
        // canonical `impl_view_reborrow!` is parametric in `'a`.
        unsafe impl ViewLifetimeParametric for PanicOnFirstDropView<'static> {}

        impl<'a> MessageView<'a> for PanicOnFirstDropView<'a> {
            type Owned = SimpleMessage;
            fn merge_view_field(
                &mut self,
                _tag: crate::encoding::Tag,
                cur: &'a [u8],
                _before_tag: &'a [u8],
                _ctx: crate::DecodeContext<'_>,
            ) -> Result<&'a [u8], DecodeError> {
                Ok(cur)
            }

            fn decode_view(buf: &'a [u8]) -> Result<Self, DecodeError> {
                Ok(PanicOnFirstDropView {
                    inner: SimpleMessageView::decode_view(buf)?,
                    _owned: alloc::string::String::from("owned"),
                })
            }

            fn to_owned_message(&self) -> Result<SimpleMessage, DecodeError> {
                self.inner.to_owned_message()
            }
        }

        DROP_COUNT.store(0, Ordering::SeqCst);
        let bytes = encode_simple(3, "unwind");
        let view = OwnedView::<PanicOnFirstDropView<'static>>::decode(bytes).unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| view.into_bytes()));
        assert!(result.is_err(), "the view's panic must propagate");
        assert_eq!(
            DROP_COUNT.load(Ordering::SeqCst),
            1,
            "view dropped exactly once"
        );
    }

    #[test]
    fn owned_view_name_borrows_from_bytes_buffer() {
        let bytes = encode_simple(42, "borrowed");
        let view = OwnedView::<SimpleMessageView<'static>>::decode(bytes).unwrap();
        let buf = view.bytes();
        let buf_start = buf.as_ptr() as usize;
        let buf_end = buf_start + buf.len();
        let name_ptr = view.reborrow().name.as_ptr() as usize;
        assert!(
            (buf_start..buf_end).contains(&name_ptr),
            "view name should point into the Bytes buffer"
        );
    }

    #[test]
    fn owned_view_concurrent_read() {
        use alloc::sync::Arc;

        let bytes = encode_simple(42, "concurrent");
        let view = Arc::new(OwnedView::<SimpleMessageView<'static>>::decode(bytes).unwrap());
        let handles: alloc::vec::Vec<_> = (0..4)
            .map(|_| {
                let v = Arc::clone(&view);
                std::thread::spawn(move || {
                    assert_eq!(v.reborrow().id, 42);
                    assert_eq!(v.reborrow().name, "concurrent");
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    }

    #[test]
    fn owned_view_from_parts_roundtrip() {
        let bytes = encode_simple(42, "parts");
        // Decode a view from the bytes, then wrap via from_parts.
        // SAFETY: `view` was decoded from `bytes`.
        let view = unsafe {
            let slice: &'static [u8] = core::mem::transmute::<&[u8], &'static [u8]>(&bytes);
            let decoded = SimpleMessageView::decode_view(slice).unwrap();
            OwnedView::<SimpleMessageView<'static>>::from_parts(bytes, decoded)
        };
        assert_eq!(view.reborrow().id, 42);
        assert_eq!(view.reborrow().name, "parts");
    }

    // ── ViewReborrow / OwnedView::reborrow ───────────────────────────────

    #[test]
    fn reborrow_fields_match_original() {
        let bytes = encode_simple(7, "hello");
        let owned = OwnedView::<SimpleMessageView<'static>>::decode(bytes).unwrap();
        let reborrowed: &SimpleMessageView<'_> = owned.reborrow();
        assert_eq!(reborrowed.id, 7);
        assert_eq!(reborrowed.name, "hello");
        // The reborrowed &str must point into the Bytes buffer, not a copy.
        let buf_start = owned.bytes().as_ptr() as usize;
        let buf_end = buf_start + owned.bytes().len();
        assert!((buf_start..buf_end).contains(&(reborrowed.name.as_ptr() as usize)));
    }

    #[test]
    fn reborrow_does_not_consume_owned_view() {
        let bytes = encode_simple(1, "world");
        let owned = OwnedView::<SimpleMessageView<'static>>::decode(bytes).unwrap();
        let r1: &SimpleMessageView<'_> = owned.reborrow();
        let r2: &SimpleMessageView<'_> = owned.reborrow();
        assert_eq!(r1.name, r2.name);
        // `owned` still usable here
        assert_eq!(owned.reborrow().name, "world");
    }
    // ── Lazy views ───────────────────────────────────────────────────────

    /// Hand-written lazy view of `SimpleMessage`, shaped like generated
    /// `FooLazyView` code: scalars borrowed, one flat scan, fragment merge.
    #[derive(Clone, Debug, Default, PartialEq)]
    struct SimpleLazyView<'a> {
        pub id: i32,
        pub name: &'a str,
    }

    impl<'a> LazyMessageView<'a> for SimpleLazyView<'a> {
        type Owned = SimpleMessage;

        fn decode_lazy(buf: &'a [u8]) -> Result<Self, DecodeError> {
            let limit = core::cell::Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);
            Self::decode_lazy_with_ctx(
                buf,
                crate::DecodeContext::new(crate::RECURSION_LIMIT, &limit),
            )
        }

        fn decode_lazy_with_ctx(
            buf: &'a [u8],
            ctx: crate::DecodeContext<'_>,
        ) -> Result<Self, DecodeError> {
            let mut view = SimpleLazyView::default();
            view.merge_lazy(buf, ctx)?;
            Ok(view)
        }

        fn merge_lazy(
            &mut self,
            buf: &'a [u8],
            ctx: crate::DecodeContext<'_>,
        ) -> Result<(), DecodeError> {
            let mut cursor: &'a [u8] = buf;
            while !cursor.is_empty() {
                let tag = crate::encoding::Tag::decode(&mut cursor)?;
                match tag.field_number() {
                    1 => self.id = crate::types::decode_int32(&mut cursor)?,
                    2 => self.name = crate::types::borrow_str(&mut cursor)?,
                    _ => crate::encoding::skip_unknown_field(tag, &mut cursor, ctx)?,
                }
            }
            Ok(())
        }

        fn to_owned_message(&self) -> Result<SimpleMessage, DecodeError> {
            Ok(SimpleMessage {
                id: self.id,
                name: self.name.into(),
            })
        }
    }

    #[test]
    fn deferred_children_preserve_rejection_separately_from_storage_exhaustion() {
        let allowance = core::cell::Cell::new(1);
        let ctx = crate::DecodeContext::new(8, &allowance);
        ctx.register_unknown_field().unwrap();
        assert_eq!(ctx.remaining_unknown_fields(), 0);
        assert!(!ctx.rejects_unknown_fields());
        let wire = &[0x18, 1][..]; // Unknown to SimpleLazyView.
        let mut singular = LazyMessageFieldView::<SimpleLazyView<'_>>::unset();
        singular.push_fragment(wire, ctx);
        assert!(singular.get().is_ok());
        assert!(singular.clone().get().is_ok());
        let mut repeated = LazyRepeatedView::<SimpleLazyView<'_>>::new();
        repeated.push_bytes(wire, ctx);
        assert!(repeated.get(0).unwrap().is_ok());
        assert!(repeated.clone().iter().next().unwrap().is_ok());

        let allowance = core::cell::Cell::new(0);
        let strict = crate::DecodeContext::new(8, &allowance).with_unknown_field_rejection(true);
        let mut singular = LazyMessageFieldView::<SimpleLazyView<'_>>::unset();
        singular.push_fragment(wire, strict);
        assert_eq!(singular.get(), Err(DecodeError::UnknownFieldRejected));
        let mut repeated = LazyRepeatedView::<SimpleLazyView<'_>>::new();
        repeated.push_bytes(wire, strict);
        assert_eq!(
            repeated.get(0).unwrap(),
            Err(DecodeError::UnknownFieldRejected)
        );
    }

    fn full_budget_ctx(cell: &core::cell::Cell<usize>) -> crate::DecodeContext<'_> {
        crate::DecodeContext::new(crate::RECURSION_LIMIT, cell)
    }

    #[test]
    fn lazy_message_field_view_decodes_on_access() {
        let bytes = encode_simple(42, "lazy");
        let unset = LazyMessageFieldView::<SimpleLazyView<'_>>::unset();
        assert!(unset.is_unset());
        assert!(unset.fragments().is_empty());
        assert!(unset.get().unwrap().is_none());
        assert_eq!(unset.get_or_default().unwrap(), SimpleLazyView::default());

        let lazy = LazyMessageFieldView::<SimpleLazyView<'_>>::from_bytes(&bytes);
        assert!(lazy.is_set());
        assert_eq!(lazy.fragments(), &[&bytes[..]]);
        let v = lazy.get().unwrap().expect("set");
        assert_eq!((v.id, v.name), (42, "lazy"));
        // Re-decodes each call (no cache).
        assert_eq!(lazy.get().unwrap().unwrap().id, 42);
        assert_eq!(v.to_owned_message().unwrap().name, "lazy");
    }

    #[test]
    fn lazy_message_field_view_merges_fragments() {
        // A singular message field split across wire occurrences must merge:
        // fragment 1 sets `name`, fragment 2 sets `id`; the merged view has
        // both, matching the eager/owned decoders.
        let frag1 = encode_simple(0, "from-frag-1");
        let frag2 = encode_simple(7, "");
        let cell = core::cell::Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);

        let mut lazy = LazyMessageFieldView::<SimpleLazyView<'_>>::unset();
        lazy.push_fragment(&frag1, full_budget_ctx(&cell));
        assert_eq!(lazy.fragments().len(), 1);
        lazy.push_fragment(&frag2, full_budget_ctx(&cell));
        assert_eq!(lazy.fragments(), &[&frag1[..], &frag2[..]]);

        let v = lazy.get().unwrap().expect("set");
        assert_eq!((v.id, v.name), (7, "from-frag-1"));

        // Later fragments overwrite singular scalars (last-wins).
        let frag3 = encode_simple(9, "final");
        lazy.push_fragment(&frag3, full_budget_ctx(&cell));
        assert_eq!(lazy.fragments().len(), 3);
        let v = lazy.get().unwrap().expect("set");
        assert_eq!((v.id, v.name), (9, "final"));
    }

    #[test]
    fn lazy_message_field_view_records_smallest_budgets() {
        // Budgets recorded across pushes are min-combined, and the recorded
        // allowance replays per access (capture-then-replay).
        let bytes = encode_simple(1, "x");
        let cell_big = core::cell::Cell::new(500);
        let cell_small = core::cell::Cell::new(3);

        let mut lazy = LazyMessageFieldView::<SimpleLazyView<'_>>::unset();
        lazy.push_fragment(&bytes, crate::DecodeContext::new(80, &cell_big));
        lazy.push_fragment(&bytes, crate::DecodeContext::new(50, &cell_small));
        // Decoding succeeds — SimpleLazyView has no unknowns or nesting here;
        // the recorded budgets only bound what access may consume.
        assert!(lazy.get().unwrap().is_some());
    }

    #[test]
    fn lazy_message_field_view_clone_default_debug() {
        let bytes = encode_simple(1, "x");
        let cell = core::cell::Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);
        let mut lazy = LazyMessageFieldView::<SimpleLazyView<'_>>::default();
        assert!(lazy.is_unset());
        lazy.push_fragment(&bytes, full_budget_ctx(&cell));
        lazy.push_fragment(&bytes, full_budget_ctx(&cell));
        let cloned = lazy.clone();
        assert_eq!(cloned.fragments(), lazy.fragments());
        let dbg = alloc::format!("{lazy:?}");
        assert!(dbg.contains("is_set: true"), "{dbg}");
        assert!(dbg.contains("fragments: 2"), "{dbg}");
    }

    #[test]
    fn lazy_message_field_view_malformed_errors_on_access() {
        // 0xFF starts a tag whose varint never terminates — invalid.
        let malformed = [0xFFu8; 3];
        let lazy = LazyMessageFieldView::<SimpleLazyView<'_>>::from_bytes(&malformed);
        // Deferred validation: construction succeeds, access fails.
        assert!(lazy.is_set());
        assert!(lazy.get().is_err());
    }

    #[test]
    fn lazy_repeated_view_decodes_per_element() {
        let b0 = encode_simple(1, "a");
        let b1 = encode_simple(2, "b");
        let cell = core::cell::Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);
        let mut rep = LazyRepeatedView::<SimpleLazyView<'_>>::new();
        assert!(rep.is_empty());
        rep.push_bytes(&b0, full_budget_ctx(&cell));
        rep.push_bytes(&b1, full_budget_ctx(&cell));
        assert_eq!(rep.len(), 2);
        assert_eq!(rep.raw_elements(), &[&b0[..], &b1[..]]);
        assert_eq!(rep.get(0).unwrap().unwrap().name, "a");
        assert_eq!(rep.get(1).unwrap().unwrap().id, 2);
        assert!(rep.get(2).is_none());
    }

    #[test]
    fn lazy_repeated_view_iter() {
        let bufs: alloc::vec::Vec<Bytes> = (1..=3)
            .map(|i| encode_simple(i, core::str::from_utf8(&[b'a' + i as u8]).unwrap()))
            .collect();
        let cell = core::cell::Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);
        let mut rep = LazyRepeatedView::<SimpleLazyView<'_>>::new();
        for b in &bufs {
            rep.push_bytes(b, full_budget_ctx(&cell));
        }

        let iter = rep.iter();
        assert_eq!(iter.len(), 3);
        let ids: alloc::vec::Vec<i32> = iter.map(|r| r.unwrap().id).collect();
        assert_eq!(ids, [1, 2, 3]);

        // IntoIterator for &LazyRepeatedView.
        let names: alloc::vec::Vec<&str> = (&rep).into_iter().map(|r| r.unwrap().name).collect();
        assert_eq!(names, ["b", "c", "d"]);

        // DoubleEndedIterator.
        let rev_ids: alloc::vec::Vec<i32> = rep.iter().rev().map(|r| r.unwrap().id).collect();
        assert_eq!(rev_ids, [3, 2, 1]);
    }

    #[test]
    fn lazy_repeated_view_iter_surfaces_element_errors() {
        let good = encode_simple(1, "ok");
        let malformed = [0xFFu8; 3];
        let cell = core::cell::Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);
        let mut rep = LazyRepeatedView::<SimpleLazyView<'_>>::new();
        rep.push_bytes(&good, full_budget_ctx(&cell));
        rep.push_bytes(&malformed, full_budget_ctx(&cell));
        let results: alloc::vec::Vec<_> = rep.iter().collect();
        assert!(results[0].is_ok());
        assert!(results[1].is_err());
        let cloned = rep.clone();
        assert_eq!(cloned.len(), 2);
    }

    #[cfg(feature = "std")]
    mod lazy_repeated_iter_tests {
        use super::*;
        use core::cell::Cell;

        std::thread_local! {
            static DECODE_CALLS: Cell<usize> = const { Cell::new(0) };
        }

        #[derive(Clone, Debug)]
        struct CountingLazyView<'a>(SimpleLazyView<'a>);

        impl<'a> LazyMessageView<'a> for CountingLazyView<'a> {
            type Owned = SimpleMessage;

            fn decode_lazy(buf: &'a [u8]) -> Result<Self, DecodeError> {
                DECODE_CALLS.with(|calls| calls.set(calls.get() + 1));
                SimpleLazyView::decode_lazy(buf).map(Self)
            }

            fn decode_lazy_with_ctx(
                buf: &'a [u8],
                ctx: crate::DecodeContext<'_>,
            ) -> Result<Self, DecodeError> {
                DECODE_CALLS.with(|calls| calls.set(calls.get() + 1));
                SimpleLazyView::decode_lazy_with_ctx(buf, ctx).map(Self)
            }

            fn merge_lazy(
                &mut self,
                buf: &'a [u8],
                ctx: crate::DecodeContext<'_>,
            ) -> Result<(), DecodeError> {
                self.0.merge_lazy(buf, ctx)
            }

            fn to_owned_message(&self) -> Result<SimpleMessage, DecodeError> {
                self.0.to_owned_message()
            }
        }

        fn repeated(
            elements: &[&'static [u8]],
        ) -> LazyRepeatedView<'static, CountingLazyView<'static>> {
            DECODE_CALLS.with(|calls| calls.set(0));
            let cell = Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);
            let mut rep = LazyRepeatedView::new();
            for &element in elements {
                rep.push_bytes(element, full_budget_ctx(&cell));
            }
            rep
        }

        fn decode_calls() -> usize {
            DECODE_CALLS.with(Cell::get)
        }

        #[test]
        fn nth_decodes_only_selected_elements() {
            let rep = repeated(&[b"\x08\x01", b"\x08\x02", b"\x08\x03", b"\x08\x04"]);
            let mut iter = rep.iter();
            assert_eq!(iter.nth(2).unwrap().unwrap().0.id, 3);
            assert_eq!(decode_calls(), 1);
            assert_eq!(iter.len(), 1);
            assert_eq!(iter.next().unwrap().unwrap().0.id, 4);
            assert_eq!(decode_calls(), 2);
            assert!(iter.next().is_none());
            assert_eq!(decode_calls(), 2);
        }

        #[test]
        fn count_and_last_decode_at_most_one_element() {
            let rep = repeated(&[b"\x08\x01", b"\x08\x02", b"\x08\x03"]);
            assert_eq!(rep.iter().count(), 3);
            assert_eq!(decode_calls(), 0);
            assert_eq!(rep.iter().last().unwrap().unwrap().0.id, 3);
            assert_eq!(decode_calls(), 1);
            assert!(repeated(&[]).iter().last().is_none());
            assert_eq!(decode_calls(), 0);
        }

        #[test]
        fn count_and_last_do_not_validate_skipped_elements() {
            let rep = repeated(&[b"\xff", b"\x08\x02"]);
            assert_eq!(rep.iter().count(), 2);
            assert_eq!(rep.iter().last().unwrap().unwrap().0.id, 2);
            assert_eq!(decode_calls(), 1);
        }

        #[test]
        fn nth_back_decodes_only_selected_elements() {
            let rep = repeated(&[b"\x08\x01", b"\x08\x02", b"\x08\x03", b"\x08\x04"]);
            let mut iter = rep.iter();
            assert_eq!(iter.nth_back(2).unwrap().unwrap().0.id, 2);
            assert_eq!(decode_calls(), 1);
            assert_eq!(iter.len(), 1);
            assert_eq!(iter.next_back().unwrap().unwrap().0.id, 1);
            assert_eq!(decode_calls(), 2);
            assert!(iter.next_back().is_none());
            assert_eq!(decode_calls(), 2);
        }

        #[test]
        fn out_of_range_skips_exhaust_without_decoding() {
            for elements in [
                &[][..],
                &[&b"\x08\x01"[..]][..],
                &[&b"\x08\x01"[..], &b"\x08\x02"[..]][..],
            ] {
                for n in [elements.len(), elements.len() + 1, usize::MAX] {
                    for from_back in [false, true] {
                        let rep = repeated(elements);
                        let mut iter = rep.iter();
                        let result = if from_back {
                            iter.nth_back(n)
                        } else {
                            iter.nth(n)
                        };
                        assert!(result.is_none());
                        assert_eq!(iter.len(), 0);
                        assert_eq!(iter.size_hint(), (0, Some(0)));
                        assert!(iter.next().is_none());
                        assert!(iter.next_back().is_none());
                        assert_eq!(decode_calls(), 0, "n={n}, from_back={from_back}");
                    }
                }
            }
        }

        #[test]
        fn skips_preserve_element_errors_and_remaining_items() {
            for from_back in [false, true] {
                let rep = repeated(&[b"\x08\x01", b"\xff", b"\x08\x03"]);
                let mut iter = rep.iter();
                let result = if from_back {
                    iter.nth_back(1)
                } else {
                    iter.nth(1)
                };
                assert_eq!(result.unwrap().unwrap_err(), DecodeError::UnexpectedEof);
                assert_eq!(decode_calls(), 1);
                assert_eq!(iter.len(), 1);
                let remaining = if from_back {
                    iter.next_back()
                } else {
                    iter.next()
                };
                assert_eq!(
                    remaining.unwrap().unwrap().0.id,
                    if from_back { 1 } else { 3 }
                );
                assert_eq!(decode_calls(), 2);
            }

            let rep = repeated(&[b"\xff", b"\x08\x02", b"\xff"]);
            assert_eq!(rep.iter().nth(1).unwrap().unwrap().0.id, 2);
            assert_eq!(rep.iter().nth_back(1).unwrap().unwrap().0.id, 2);
            assert_eq!(decode_calls(), 2);
        }

        #[test]
        #[allow(clippy::iter_nth_zero)]
        fn skips_mix_with_both_ends_and_clone() {
            let rep = repeated(&[
                b"\x08\x01",
                b"\x08\x02",
                b"\x08\x03",
                b"\x08\x04",
                b"\x08\x05",
                b"\x08\x06",
            ]);
            let mut iter = rep.iter();
            assert_eq!(iter.nth(1).unwrap().unwrap().0.id, 2);
            assert_eq!(iter.nth_back(1).unwrap().unwrap().0.id, 5);
            assert_eq!(iter.size_hint(), (2, Some(2)));
            assert_eq!(decode_calls(), 2);
            let mut cloned = iter.clone();
            assert_eq!(iter.nth(0).unwrap().unwrap().0.id, 3);
            assert_eq!(iter.nth_back(0).unwrap().unwrap().0.id, 4);
            assert!(iter.nth(0).is_none());
            assert_eq!(cloned.nth_back(0).unwrap().unwrap().0.id, 4);
            assert_eq!(cloned.nth(0).unwrap().unwrap().0.id, 3);
            assert!(cloned.nth_back(0).is_none());
            assert_eq!(decode_calls(), 6);
        }

        #[test]
        fn skip_adapter_next_decodes_only_yielded_elements() {
            let rep = repeated(&[b"\xff", b"\xff", b"\x08\x03", b"\x08\x04"]);
            let mut iter = rep.iter().skip(2);
            assert_eq!(iter.next().unwrap().unwrap().0.id, 3);
            assert_eq!(iter.next().unwrap().unwrap().0.id, 4);
            assert!(iter.next().is_none());
            assert_eq!(decode_calls(), 2);

            let rep = repeated(&[b"\x08\x01", b"\x08\x02", b"\xff", b"\xff"]);
            let mut iter = rep.iter().rev().skip(2);
            assert_eq!(iter.next().unwrap().unwrap().0.id, 2);
            assert_eq!(iter.next().unwrap().unwrap().0.id, 1);
            assert!(iter.next().is_none());
            assert_eq!(decode_calls(), 2);
        }
    }

    // ── Encode-side 2 GiB guard tests ──────────────────────────────────

    /// Test double whose `compute_size` reports a caller-chosen value and
    /// whose `write_to` writes nothing — exercises the over-limit paths
    /// without materializing gigabytes.
    #[derive(Clone, Debug, Default, PartialEq)]
    struct SizedView {
        reported_size: u32,
    }

    impl<'a> MessageView<'a> for SizedView {
        type Owned = SimpleMessage;
        fn merge_view_field(
            &mut self,
            _tag: crate::encoding::Tag,
            cur: &'a [u8],
            _before_tag: &'a [u8],
            _ctx: crate::DecodeContext<'_>,
        ) -> Result<&'a [u8], DecodeError> {
            Ok(cur)
        }
        fn decode_view(_buf: &'a [u8]) -> Result<Self, DecodeError> {
            Ok(Self::default())
        }
        fn to_owned_message(&self) -> Result<SimpleMessage, DecodeError> {
            Ok(SimpleMessage::default())
        }
    }

    impl<'a> ViewEncode<'a> for SizedView {
        fn compute_size(&self, _cache: &mut crate::SizeCache) -> u32 {
            self.reported_size
        }
        fn write_to(&self, _cache: &mut crate::SizeCache, _buf: &mut impl EncodeSink) {}
    }

    const OVER_LIMIT: u32 = crate::MAX_MESSAGE_BYTES + 1;

    /// View double over the shared [`SizedMsg`](crate::test_doubles::SizedMsg)
    /// owned double, so `OwnedView::from_owned` can hit the over-limit
    /// encode path without materializing gigabytes.
    #[derive(Clone, Debug, Default, PartialEq)]
    struct SizedOwnedView;

    impl ViewReborrow for SizedOwnedView {
        type Reborrowed<'b> = Self;
        fn reborrow(this: &Self) -> &Self {
            this
        }
    }

    // SAFETY: a unit struct — it holds no borrows from the buffer at all.
    unsafe impl ViewLifetimeParametric for SizedOwnedView {}

    impl<'a> MessageView<'a> for SizedOwnedView {
        type Owned = crate::test_doubles::SizedMsg;
        fn merge_view_field(
            &mut self,
            _tag: crate::encoding::Tag,
            cur: &'a [u8],
            _before_tag: &'a [u8],
            _ctx: crate::DecodeContext<'_>,
        ) -> Result<&'a [u8], DecodeError> {
            Ok(cur)
        }
        fn decode_view(_buf: &'a [u8]) -> Result<Self, DecodeError> {
            Ok(Self)
        }
        fn to_owned_message(&self) -> Result<crate::test_doubles::SizedMsg, DecodeError> {
            Ok(crate::test_doubles::SizedMsg::default())
        }
    }

    #[test]
    fn owned_view_from_owned_over_limit_errs_not_panics() {
        // from_owned is a Result-returning API: an over-limit message must
        // surface as Err(MessageTooLarge), never a panic from the interior
        // encode.
        let msg = crate::test_doubles::SizedMsg {
            reported_size: OVER_LIMIT,
        };
        let res = OwnedView::<SizedOwnedView>::from_owned(&msg);
        assert!(matches!(res, Err(DecodeError::MessageTooLarge)));
    }

    #[test]
    #[should_panic(expected = "2 GiB protobuf limit")]
    fn view_encode_over_limit_panics() {
        let view = SizedView {
            reported_size: OVER_LIMIT,
        };
        let mut buf = alloc::vec::Vec::new();
        view.encode(&mut buf);
    }

    #[test]
    #[should_panic(expected = "2 GiB protobuf limit")]
    fn view_encoded_len_over_limit_panics() {
        let view = SizedView {
            reported_size: OVER_LIMIT,
        };
        let _ = view.encoded_len();
    }

    #[test]
    #[should_panic(expected = "2 GiB protobuf limit")]
    fn view_encode_length_delimited_over_limit_panics() {
        let view = SizedView {
            reported_size: OVER_LIMIT,
        };
        let mut buf = alloc::vec::Vec::new();
        view.encode_length_delimited(&mut buf);
    }

    #[test]
    #[should_panic(expected = "2 GiB protobuf limit")]
    fn view_encode_to_vec_over_limit_panics() {
        let view = SizedView {
            reported_size: OVER_LIMIT,
        };
        let _ = view.encode_to_vec();
    }

    #[test]
    #[should_panic(expected = "2 GiB protobuf limit")]
    fn view_encode_to_bytes_over_limit_panics() {
        let view = SizedView {
            reported_size: OVER_LIMIT,
        };
        let _ = view.encode_to_bytes();
    }

    #[test]
    #[should_panic(expected = "2 GiB protobuf limit")]
    fn view_encode_with_cache_over_limit_panics() {
        let view = SizedView {
            reported_size: OVER_LIMIT,
        };
        let mut cache = crate::SizeCache::new();
        let mut buf = alloc::vec::Vec::new();
        view.encode_with_cache(&mut cache, &mut buf);
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "two-pass traversal mismatch")]
    fn view_encode_to_vec_ledger_catches_size_write_disagreement() {
        // An under-limit reported size with a no-op write_to: the guard
        // passes, then the debug ledger flags the two-pass divergence.
        let view = SizedView { reported_size: 3 };
        let _ = view.encode_to_vec();
    }

    #[test]
    fn view_try_encode_over_limit_errors_and_writes_nothing() {
        let view = SizedView {
            reported_size: OVER_LIMIT,
        };
        let mut buf = alloc::vec::Vec::new();
        assert_eq!(
            view.try_encode(&mut buf),
            Err(crate::EncodeError::MessageTooLarge)
        );
        assert!(buf.is_empty(), "no bytes may reach the buffer on Err");
        let mut cache = crate::SizeCache::new();
        assert_eq!(
            view.try_encode_with_cache(&mut cache, &mut buf),
            Err(crate::EncodeError::MessageTooLarge)
        );
        assert!(buf.is_empty(), "no bytes may reach the buffer on Err");
        assert_eq!(
            view.try_encode_length_delimited(&mut buf),
            Err(crate::EncodeError::MessageTooLarge)
        );
        assert!(buf.is_empty(), "not even the length prefix");
        assert_eq!(
            view.try_encode_to_vec(),
            Err(crate::EncodeError::MessageTooLarge)
        );
        assert_eq!(
            view.try_encode_to_bytes(),
            Err(crate::EncodeError::MessageTooLarge)
        );
        assert_eq!(
            view.try_encoded_len(),
            Err(crate::EncodeError::MessageTooLarge)
        );
    }

    #[test]
    fn view_try_encode_matches_encode_for_normal_views() {
        let view = SimpleMessageView {
            id: 42,
            name: "hello",
        };
        let mut expected = alloc::vec::Vec::new();
        view.encode(&mut expected);
        let mut actual = alloc::vec::Vec::new();
        view.try_encode(&mut actual).unwrap();
        assert_eq!(actual, expected);
        assert_eq!(view.try_encode_to_vec().unwrap(), expected);
        assert_eq!(view.try_encode_to_bytes().unwrap(), expected);
        assert_eq!(view.try_encoded_len().unwrap(), expected.len() as u32);
    }

    #[test]
    fn view_try_encode_bounded_within_budget_encodes_and_returns_len() {
        let view = SimpleMessageView {
            id: 42,
            name: "hello",
        };
        let mut expected = alloc::vec::Vec::new();
        view.encode(&mut expected);
        let budget = expected.len() as u32;

        let mut buf = alloc::vec::Vec::new();
        let len = view.try_encode_bounded(budget, &mut buf).unwrap();
        assert_eq!(buf, expected);
        assert_eq!(len, budget);

        // with_cache variant agrees
        let mut cache = crate::SizeCache::new();
        let mut buf2 = alloc::vec::Vec::new();
        let len2 = view
            .try_encode_bounded_with_cache(budget, &mut cache, &mut buf2)
            .unwrap();
        assert_eq!(buf2, expected);
        assert_eq!(len2, budget);
    }

    #[test]
    fn view_try_encode_bounded_over_budget_errors_and_writes_nothing() {
        let view = SimpleMessageView {
            id: 42,
            name: "hello",
        };
        let len = view.encoded_len();
        let budget = len - 1;

        let mut buf = alloc::vec::Vec::new();
        assert_eq!(
            view.try_encode_bounded(budget, &mut buf),
            Err(crate::EncodeError::ExceedsBudget {
                len,
                max_bytes: budget
            })
        );
        assert!(buf.is_empty(), "nothing written on budget exceeded");
    }

    #[test]
    fn view_try_encode_bounded_over_protobuf_limit_errors_as_too_large() {
        let view = SizedView {
            reported_size: OVER_LIMIT,
        };
        let mut buf = alloc::vec::Vec::new();
        assert_eq!(
            view.try_encode_bounded(u32::MAX, &mut buf),
            Err(crate::EncodeError::MessageTooLarge)
        );
        assert!(buf.is_empty());
    }

    #[test]
    fn pool_try_encode_view_bounded_within_budget_encodes_and_returns_len() {
        let view = SimpleMessageView {
            id: 7,
            name: "pooled",
        };
        let mut expected = alloc::vec::Vec::new();
        view.encode(&mut expected);
        let budget = expected.len() as u32;

        let mut pool = crate::SizeCachePool::sequential(64);
        let mut buf = alloc::vec::Vec::new();
        let len = pool
            .try_encode_view_bounded(&view, budget, &mut buf)
            .unwrap();
        assert_eq!(buf, expected);
        assert_eq!(len, budget);
    }

    #[test]
    fn pool_try_encode_view_bounded_over_budget_errors_and_buffer_returned() {
        let view = SimpleMessageView {
            id: 7,
            name: "pooled",
        };
        let len = view.encoded_len();
        let budget = len - 1;

        let mut pool = crate::SizeCachePool::sequential(64);
        let mut buf = alloc::vec::Vec::new();
        assert_eq!(
            pool.try_encode_view_bounded(&view, budget, &mut buf),
            Err(crate::EncodeError::ExceedsBudget {
                len,
                max_bytes: budget
            })
        );
        assert!(buf.is_empty());
        // Pool buffer must be returned on Err — a subsequent call must succeed.
        assert_eq!(
            pool.try_encode_view_bounded(&view, len, &mut buf).unwrap(),
            len
        );
    }
}

#[cfg(test)]
mod unknown_fields_view_repr {
    use super::UnknownFieldsView;

    // Every generated view embeds this by value, so it must stay pointer-sized
    // and hold no inline heap owner; otherwise views regress to being moved by
    // out-of-line `memcpy` rather than inline vector stores.
    #[test]
    fn handle_is_pointer_sized() {
        assert_eq!(
            core::mem::size_of::<UnknownFieldsView<'_>>(),
            core::mem::size_of::<usize>()
        );
    }

    // `UnknownFieldsView` is reachable from every generated view, so it is part
    // of the public surface downstream code puts in its own types.
    #[test]
    fn is_send_and_sync() {
        fn assert_send<T: Send>() {}
        fn assert_sync<T: Sync>() {}
        assert_send::<UnknownFieldsView<'_>>();
        assert_sync::<UnknownFieldsView<'_>>();
    }

    #[test]
    fn debug_shows_the_length_of_unknown_fields_and_not_their_bytes() {
        let mut ufv = UnknownFieldsView::new();
        ufv.push_raw(&[0x08, 0x2a]);
        assert_eq!(
            format!("{ufv:?}"),
            "UnknownFieldsView { encoded_len: 2, .. }"
        );
    }
}
