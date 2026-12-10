package com.acme.billing

import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow

/** Settles invoices asynchronously: load, validate, charge, ship, notify. */
class SettlementFlow(
    private val ledger: Ledger,
    private val gateway: Gateway,
) {
    /** Settles every invoice and emits one receipt for each. */
    fun settle(ids: List<String>): Flow<Receipt> = flow {
        for (id in ids) {
            val invoice = load(id)
            validate(invoice)
            val receipt = charge(invoice)
            emit(receipt)
            notify(receipt)
        }
    }

    suspend fun load(id: String): Invoice =
        coroutineScope { async { ledger.find(id) }.await() }

    fun validate(invoice: Invoice) {
        require(invoice.open) { "invoice ${invoice.id} is closed" }
        require(invoice.total.cents > 0) { "invoice ${invoice.id} is empty" }
    }

    suspend fun charge(invoice: Invoice): Receipt = coroutineScope {
        val payment = async { gateway.charge(invoice.total) }
        val stock = async { ledger.reserve(invoice) }
        Receipt(invoice.id, payment.await(), stock.await())
    }

    suspend fun ship(receipt: Receipt) {
        ledger.markShipped(receipt.invoiceId)
    }

    suspend fun notify(receipt: Receipt) {
        gateway.email(receipt.invoiceId, "settled")
    }
}
