// Static width, signedness, and packed typedef casts (IEEE 1800-2023 §6.24.1).
//% clock clk
//% reset -expression {rst}
//= packed_range_cast.a_width_cast proven
//= packed_range_cast.a_signed_cast proven
//= packed_range_cast.a_struct_cast proven
//= packed_range_cast.a_signed_cex cex
module packed_range_cast (
  input  logic       clk,
  input  logic       rst,
  input  logic [7:0] x,
  input  logic [3:0] y,
  output logic [3:0] lo_cast,
  output logic       signed_neg,
  output logic [7:0] struct_pack
);
  typedef struct packed {
    logic [3:0] hi;
    logic [3:0] lo;
  } nibble_pair_t;

  nibble_pair_t pair_v;

  always_ff @(posedge clk) begin
    if (rst) begin
      lo_cast     <= 4'd0;
      signed_neg  <= 1'b0;
      struct_pack <= 8'd0;
    end else begin
      lo_cast     <= 4'(x);
      signed_neg  <= (signed'(y) < 0);
      pair_v      = nibble_pair_t'({x[3:0], y});
      struct_pack <= {pair_v.lo, pair_v.hi};
    end
  end

  a_width_cast:  assert property (@(posedge clk) disable iff (rst)
                    1'b1 |=> lo_cast == $past(x[3:0]));
  a_signed_cast: assert property (@(posedge clk) disable iff (rst)
                    1'b1 |=> signed_neg == $past(y[3]));
  a_struct_cast: assert property (@(posedge clk) disable iff (rst)
                    1'b1 |=> struct_pack == {$past(y), $past(x[3:0])});
  a_signed_cex:  assert property (@(posedge clk) disable iff (rst)
                    1'b1 |=> signed_neg == 1'b0);
endmodule
