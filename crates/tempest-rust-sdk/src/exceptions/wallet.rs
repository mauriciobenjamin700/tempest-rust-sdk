//! The wallet and payout errors: Python's `exceptions.wallet`.

use super::http::generic_exception;
use crate::exceptions::{AppException, Details, MessageParams};

generic_exception!(
    /// 409: a debit asks for more than the wallet can give.
    ///
    /// For a withdrawal "can give" means the **available** balance, the
    /// balance minus credits still on hold, not the whole balance.
    InsufficientBalanceException,
    409,
    "WALLET_INSUFFICIENT_BALANCE",
    "Insufficient wallet balance",
    "Raised when a debit asks for more than the wallet can give."
);

generic_exception!(
    /// 502: the payout provider definitively refused the transfer.
    ///
    /// Definitive means the money did not leave, so the wallet debit can
    /// be returned safely; `WalletService::withdraw` does that before
    /// answering with this error.
    PayoutRejectedException,
    502,
    "WALLET_PAYOUT_REJECTED",
    "Payout rejected by the provider",
    "Raised when the payout provider definitively refused the transfer."
);

generic_exception!(
    /// 502: the payout outcome is unknown.
    ///
    /// A timeout, a dropped connection or an answer that cannot be read:
    /// the money may or may not have left. The wallet debit is **kept**
    /// (giving it back would let the same balance be paid twice) and the
    /// case is logged for reconciliation against the provider.
    PayoutUncertainException,
    502,
    "WALLET_PAYOUT_UNCERTAIN",
    "Payout outcome unknown",
    "Raised when the payout outcome is unknown."
);

generic_exception!(
    /// 404: no manual payout row has the given id.
    ManualPayoutNotFoundException,
    404,
    "WALLET_MANUAL_PAYOUT_NOT_FOUND",
    "Manual payout not found",
    "Raised when no manual payout row has the given id."
);

generic_exception!(
    /// 409: a manual payout is no longer `PENDING`.
    ///
    /// Another administrator (or a retry of the same request) already
    /// marked it paid or refused it, or the e-mail to the administrators
    /// failed and it was canceled. Nothing changed.
    ManualPayoutNotPendingException,
    409,
    "WALLET_MANUAL_PAYOUT_NOT_PENDING",
    "Manual payout is no longer pending",
    "Raised when a manual payout is no longer PENDING."
);

generic_exception!(
    /// 409: a payout must carry a receipt to be marked paid and has none.
    ManualPayoutReceiptMissingException,
    409,
    "WALLET_MANUAL_PAYOUT_RECEIPT_MISSING",
    "Manual payout has no receipt attached",
    "Raised when a payout must carry a receipt to be marked paid and has none."
);
