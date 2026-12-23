//! The webhook events `OpenPix` delivers.

use crate::locations::str_enum;

str_enum! {
    /// A webhook event name, as `OpenPix` sends it in the `event` field.
    ///
    /// Only part of the values has the `OPENPIX:` prefix: that is the
    /// provider's shape. `OpenPix` adds events between releases of this
    /// crate: [`from_value`](Self::from_value) answers `None` for those.
    OpenPixEventEnum {
        /// `OPENPIX:CHARGE_CREATED`.
        ChargeCreated => "OPENPIX:CHARGE_CREATED",
        /// `OPENPIX:CHARGE_COMPLETED`.
        ChargeCompleted => "OPENPIX:CHARGE_COMPLETED",
        /// `OPENPIX:CHARGE_EXPIRED`.
        ChargeExpired => "OPENPIX:CHARGE_EXPIRED",
        /// `OPENPIX:CHARGE_COMPLETED_NOT_SAME_CUSTOMER_PAYER`.
        ChargeCompletedNotSameCustomerPayer => "OPENPIX:CHARGE_COMPLETED_NOT_SAME_CUSTOMER_PAYER",
        /// `OPENPIX:TRANSACTION_RECEIVED`.
        TransactionReceived => "OPENPIX:TRANSACTION_RECEIVED",
        /// `OPENPIX:TRANSACTION_REFUND_RECEIVED`.
        TransactionRefundReceived => "OPENPIX:TRANSACTION_REFUND_RECEIVED",
        /// `PIX_TRANSACTION_REFUND_RECEIVED_CONFIRMED`.
        PixTransactionRefundReceivedConfirmed => "PIX_TRANSACTION_REFUND_RECEIVED_CONFIRMED",
        /// `PIX_TRANSACTION_REFUND_SENT_CONFIRMED`.
        PixTransactionRefundSentConfirmed => "PIX_TRANSACTION_REFUND_SENT_CONFIRMED",
        /// `PIX_TRANSACTION_REFUND_RECEIVED_REJECTED`.
        PixTransactionRefundReceivedRejected => "PIX_TRANSACTION_REFUND_RECEIVED_REJECTED",
        /// `PIX_TRANSACTION_REFUND_SENT_REJECTED`.
        PixTransactionRefundSentRejected => "PIX_TRANSACTION_REFUND_SENT_REJECTED",
        /// `OPENPIX:MOVEMENT_CONFIRMED`.
        MovementConfirmed => "OPENPIX:MOVEMENT_CONFIRMED",
        /// `OPENPIX:MOVEMENT_FAILED`.
        MovementFailed => "OPENPIX:MOVEMENT_FAILED",
        /// `OPENPIX:MOVEMENT_REMOVED`.
        MovementRemoved => "OPENPIX:MOVEMENT_REMOVED",
        /// `OPENPIX:DISPUTE_CREATED`.
        DisputeCreated => "OPENPIX:DISPUTE_CREATED",
        /// `OPENPIX:DISPUTE_ACCEPTED`.
        DisputeAccepted => "OPENPIX:DISPUTE_ACCEPTED",
        /// `OPENPIX:DISPUTE_REJECTED`.
        DisputeRejected => "OPENPIX:DISPUTE_REJECTED",
        /// `OPENPIX:DISPUTE_CANCELED`.
        DisputeCanceled => "OPENPIX:DISPUTE_CANCELED",
        /// `ACCOUNT_REGISTER_APPROVED`.
        AccountRegisterApproved => "ACCOUNT_REGISTER_APPROVED",
        /// `ACCOUNT_REGISTER_REJECTED`.
        AccountRegisterRejected => "ACCOUNT_REGISTER_REJECTED",
        /// `ACCOUNT_REGISTER_PENDING`.
        AccountRegisterPending => "ACCOUNT_REGISTER_PENDING",
        /// `PIX_AUTOMATIC_APPROVED`.
        PixAutomaticApproved => "PIX_AUTOMATIC_APPROVED",
        /// `PIX_AUTOMATIC_REJECTED`.
        PixAutomaticRejected => "PIX_AUTOMATIC_REJECTED",
        /// `PIX_AUTOMATIC_COBR_CREATED`.
        PixAutomaticCobrCreated => "PIX_AUTOMATIC_COBR_CREATED",
        /// `PIX_AUTOMATIC_COBR_APPROVED`.
        PixAutomaticCobrApproved => "PIX_AUTOMATIC_COBR_APPROVED",
        /// `PIX_AUTOMATIC_COBR_REJECTED`.
        PixAutomaticCobrRejected => "PIX_AUTOMATIC_COBR_REJECTED",
        /// `PIX_AUTOMATIC_COBR_TRY_REJECTED`.
        PixAutomaticCobrTryRejected => "PIX_AUTOMATIC_COBR_TRY_REJECTED",
        /// `PIX_AUTOMATIC_COBR_TRY_REQUESTED`.
        PixAutomaticCobrTryRequested => "PIX_AUTOMATIC_COBR_TRY_REQUESTED",
        /// `PIX_AUTOMATIC_COBR_COMPLETED`.
        PixAutomaticCobrCompleted => "PIX_AUTOMATIC_COBR_COMPLETED",
    }
}
